//! Runs one [`UiCommand`]: [`Runtime::execute`].
//! Durable `queued.*` operations use the session dispatcher; `queue.*`
//! continues to control the agent's native queue.

use std::{future::Future, pin::Pin, sync::Arc};

use noli_core::{DecidedEvent, ThreadId};
use noli_ui_api::{self as ui, MAX_HISTORY_PAGE, UiCommand, UiCommandResult as R};

use crate::runtime::{Failure, Result, Runtime, host_failure};
use crate::sources;

impl Runtime {
    /// Runs every command except `commands.status` and `access.revoke`,
    /// which the rpc layer owns.
    pub async fn execute(self: &Arc<Self>, command: UiCommand) -> Result<R> {
        self.execute_observed(command, None).await
    }

    pub(crate) async fn execute_observed(self: &Arc<Self>, command: UiCommand, correlation: Option<&str>) -> Result<R> {
        let diagnostic = matches!(&command, UiCommand::DiagnosticsGet { .. } | UiCommand::DiagnosticsExport { .. } | UiCommand::DiagnosticsCapture { .. });
        let input_activity = matches!(&command, UiCommand::InputsActivity { .. });
        let mut event = self.diagnostics.command_event(ui::DiagnosticsLayer::Runtime, &command, ui::DiagnosticsOutcome::Started);
        event.correlation_id = correlation.map(|id| self.diagnostics.token(id));
        let verbose = self.diagnostics.verbose();
        if !diagnostic && !input_activity && verbose && self.diagnostics.record(event.clone()).is_err() { tracing::warn!("Diagnostic write failed"); }
        let started = std::time::Instant::now();
        let result = self.execute_dispatch(command).await;
        if !diagnostic && ((!input_activity && self.diagnostics.verbose()) || result.is_err()) {
            event.timestamp_ms = noli_diagnostics::now_ms();
            event.duration_ms = Some(started.elapsed().as_millis().min(u64::MAX as u128) as u64);
            match &result {
                Ok(_) => event.outcome = ui::DiagnosticsOutcome::Succeeded,
                Err(error) => {
                    event.outcome = if error.class() == ui::ErrorClass::Cancelled { ui::DiagnosticsOutcome::Cancelled } else { ui::DiagnosticsOutcome::Failed };
                    event.error_class = Some(error.class());
                }
            }
            if self.diagnostics.record(event).is_err() { tracing::warn!("Diagnostic write failed"); }
        }
        result
    }

    fn execute_dispatch(self: &Arc<Self>, command: UiCommand) -> Pin<Box<dyn Future<Output = Result<R>> + Send + '_>> {
        // Select before constructing async state so callers retain only the chosen
        // family's pinned future, not the largest aggregate command poll frame.
        match command {
            command @ (UiCommand::ServerInfo | UiCommand::ServerRescan
                | UiCommand::OmpInstall | UiCommand::OmpUpdateCheck | UiCommand::OmpUpdate | UiCommand::OmpUpdatePair
                | UiCommand::BridgeUpdateCheck | UiCommand::BridgeUpdate
                | UiCommand::CodexUpdateCheck | UiCommand::CodexUpdate { .. }
                | UiCommand::ClaudeCodeUpdateCheck | UiCommand::ClaudeCodeUpdate { .. }
                | UiCommand::SettingsGet | UiCommand::SettingsPatch { .. }
                | UiCommand::PreferencesGet | UiCommand::PreferencesApply { .. }
                | UiCommand::TaskDispatcher { .. } | UiCommand::TaskDispatcherStop { .. }
                | UiCommand::TaskDispatcherResume { .. } | UiCommand::FsListFolders { .. }
                | UiCommand::ProjectsAdd { .. } | UiCommand::ProjectsRetryClone { .. }
                | UiCommand::ProjectsCancelClone { .. } | UiCommand::ProjectsBranches { .. }
                | UiCommand::ProjectsIcon { .. } | UiCommand::ProjectsIconCache { .. }
                | UiCommand::SourcesLookup { .. }) => Box::pin(self.execute_workspace(command)),
            command @ (UiCommand::TasksStart { .. } | UiCommand::TasksResume { .. }
                | UiCommand::TasksCompensate { .. } | UiCommand::TasksList { .. }
                | UiCommand::TaskAttemptStatus { .. } | UiCommand::TaskAttemptHistory { .. }
                | UiCommand::TaskAttemptStop { .. } | UiCommand::TaskHandoff { .. }
                | UiCommand::TaskHandoffRecord { .. } | UiCommand::TaskContinue { .. }
                | UiCommand::TaskAcceptanceObserve { .. }) => Box::pin(self.execute_task(command)),
            command @ (UiCommand::ThreadsListArchived { .. } | UiCommand::ThreadsCreate { .. }
                | UiCommand::ThreadsHistory { .. } | UiCommand::ThreadsBindings { .. }
                | UiCommand::ThreadsBindingHistory { .. } | UiCommand::ThreadsBranch { .. }
                | UiCommand::ThreadsRename { .. } | UiCommand::ThreadsDismissTasks { .. }
                | UiCommand::ThreadsArchive { .. } | UiCommand::ThreadsDelete { .. }
                | UiCommand::ThreadsUnarchive { .. } | UiCommand::ThreadsSettle { .. }
                | UiCommand::ThreadsCancelFinish { .. } | UiCommand::ThreadsApproveOpen { .. }
                | UiCommand::ThreadsDismissOpen { .. } | UiCommand::ThreadsUnsettle { .. }
                | UiCommand::ThreadsSnooze { .. } | UiCommand::ThreadsUnsnooze { .. }
                | UiCommand::ThreadsSetAutoSettle { .. } | UiCommand::ThreadsLinkChange { .. }
                | UiCommand::ThreadsUnlinkChange { .. } | UiCommand::ThreadsRefreshRemote { .. }
                | UiCommand::ThreadsMarkRead { .. } | UiCommand::ThreadsResolveAttention { .. }) => Box::pin(self.execute_thread(command)),
            command @ (UiCommand::AttachmentsRead { .. } | UiCommand::OmpSyncIdentity
                | UiCommand::OmpSyncExchange { .. } | UiCommand::OmpControl { .. }
                | UiCommand::SessionNative { .. } | UiCommand::TerminalOpen { .. }
                | UiCommand::TerminalWrite { .. } | UiCommand::TerminalInterrupt { .. }
                | UiCommand::TerminalResize { .. } | UiCommand::TerminalClose { .. }
                | UiCommand::TerminalRead { .. } | UiCommand::AgentsList { .. }
                | UiCommand::AgentsOutput { .. } | UiCommand::AgentsSteer { .. }
                | UiCommand::AgentsFollowUp { .. } | UiCommand::AgentsTurn { .. }
                | UiCommand::AgentsKill { .. } | UiCommand::JobsCancel { .. }) => Box::pin(self.execute_agent(command)),
            command @ (UiCommand::TurnsSend { .. } | UiCommand::TurnsCancel { .. } | UiCommand::TurnsInterrupt { .. }
                | UiCommand::QueuedAdd { .. } | UiCommand::QueuedEdit { .. }
                | UiCommand::QueuedMove { .. } | UiCommand::QueuedRemove { .. }
                | UiCommand::QueuedSteer { .. } | UiCommand::QueuedResume { .. }
                | UiCommand::InputsAnswer { .. } | UiCommand::InputsActivity { .. } | UiCommand::SessionCommands { .. }
                | UiCommand::SessionSetModel { .. } | UiCommand::SessionSetThinking { .. }
                | UiCommand::SessionSetAutoCompaction { .. } | UiCommand::SessionSetExtendedContext { .. }
                | UiCommand::SessionSetPrewalk { .. }
                | UiCommand::SessionSetApproval { .. } | UiCommand::SessionCompact { .. }
                | UiCommand::SessionHandoff { .. } | UiCommand::SessionStop { .. }) => Box::pin(self.execute_session(command)),
            command @ (UiCommand::WorkspaceSearchFiles { .. } | UiCommand::WorkspaceDiff { .. }
                | UiCommand::WorkspaceCommit { .. } | UiCommand::WorkspaceGit { .. }
                | UiCommand::WorkspaceRefreshGit { .. } | UiCommand::WorkspaceGitAction { .. }
                | UiCommand::WorkspaceConfigureForge { .. }) => Box::pin(self.execute_git(command)),
            command => Box::pin(self.execute_forge(command)),
        }
    }

    async fn execute_forge(self: &Arc<Self>, command: UiCommand) -> Result<R> {
        Ok(match command {
            UiCommand::DiagnosticsGet { filter } => R::DiagnosticsGet(self.diagnostics_report(filter).await?),
            UiCommand::DiagnosticsExport { filter } => R::DiagnosticsExport(self.diagnostics_report(filter).await?),
            UiCommand::DiagnosticsCapture { duration_minutes } => {
                self.diagnostics.capture(duration_minutes)?;
                R::DiagnosticsCapture(self.diagnostics_report(ui::DiagnosticsFilter::default()).await?)
            }
            UiCommand::Gateway { request } => R::Gateway(crate::gateway::rpc::handle(&self.gateway, request).await?),
            UiCommand::Forge { request } => R::Forge(self.forge_accounts_request(request).await?),
            UiCommand::MeshControllers => R::MeshControllers(self.mesh_controllers().await?),
            UiCommand::GatewaySync { .. } => {
                return Err(Failure::other(ui::ErrorClass::Auth, "gateway.mesh_required", "Gateway exchange requires authenticated Mesh dispatch."));
            }
            UiCommand::ContextReferencePrepare { thread_id } => R::ContextReferencePrepare(self.reference_prepare(&thread_id).await?),
            UiCommand::ContextReferenceDelegate { thread_id, destination } => R::ContextReferenceDelegate(self.reference_delegate(&thread_id, destination, "local").await?),
            UiCommand::ContextReferenceActivate { thread_id, source_machine_id, reference_id } => R::ContextReferenceActivate(self.reference_activate(&thread_id, &source_machine_id, &reference_id).await?),
            UiCommand::ContextReferenceRevoke { thread_id, reference_id } => {
                self.reference_revoke(&thread_id, &reference_id).await?;
                R::ContextReferenceRevoke
            }
            UiCommand::ContextReferenceStatus { thread_id, reference_id } => R::ContextReferenceStatus(self.reference_status(&thread_id, &reference_id).await?),
            UiCommand::WorkspaceContext { thread_id, request } =>
                R::WorkspaceContext(self.workspace_context(&thread_id, request).await?),
            UiCommand::ForgeResources { thread_id, request } =>
                R::ForgeResources(self.forge_resources_request(&thread_id, request, &tokio_util::sync::CancellationToken::new()).await?),
            UiCommand::ForgeIssues { owner, request } =>
                R::ForgeIssues(self.forge_issues_request(&owner, request, &tokio_util::sync::CancellationToken::new()).await?),
            UiCommand::ForgeReleases { owner, request } =>
                R::ForgeReleases(self.forge_releases_request(&owner, request, &tokio_util::sync::CancellationToken::new()).await?),
            UiCommand::ForgeReleaseAssets { .. } => return Err(Failure::other(ui::ErrorClass::Auth, "forge.authenticated_caller_required", "Local release files require the authenticated controlling session.")),
            UiCommand::ForgeIssueWriteRead { .. } | UiCommand::ForgeIssueDrafts { .. } => {
                return Err(Failure::other(ui::ErrorClass::Auth, "forge.authenticated_caller_required", "Issue authoring requires authenticated RPC dispatch."));
            }
            UiCommand::ForgeCi { owner, request } =>
                R::ForgeCi(self.forge_ci_request(&owner, request, &tokio_util::sync::CancellationToken::new()).await?),
            UiCommand::ForgeBoards { owner, request } =>
                R::ForgeBoards(self.forge_boards_request(&owner, request, &tokio_util::sync::CancellationToken::new()).await?),
            UiCommand::ForgeCiData { owner, request } => {
                let cancel = tokio_util::sync::CancellationToken::new();
                let _cancel_on_drop = cancel.clone().drop_guard();
                R::ForgeCiData(self.forge_ci_data_request(&owner, request, &cancel).await?)
            },
            UiCommand::ForgeCiActions { .. } => {
                return Err(Failure::other(ui::ErrorClass::Auth, "forge.authenticated_caller_required", "CI input settings require authenticated RPC dispatch."));
            }
            UiCommand::ForgeReviews { owner, request } =>
                R::ForgeReviews(self.forge_reviews_request(&owner, request, &tokio_util::sync::CancellationToken::new()).await?),
            UiCommand::ForgeMergePreview { owner, request } =>
                R::ForgeMergePreview(self.forge_merge_preview(&owner, request, &tokio_util::sync::CancellationToken::new()).await?),
            UiCommand::TaskWatches { thread_id } => {
                self.summary(&thread_id)?;
                R::TaskWatches(self.core().task_watch_summaries(&thread_id)?)
            },
            UiCommand::TaskWatchInstall { thread_id, target } => R::TaskWatchInstall(self.task_watch_install_target(&thread_id,target).await?),
            UiCommand::TaskWatchControl { thread_id, watch_id, action } => R::TaskWatchControl(self.task_watch_control_request(&thread_id,&watch_id,action).await?),
            UiCommand::TaskWatchAllowlist { project_id, users } => {
                self.core().project(&noli_core::ProjectId::new(&project_id))?;
                if let Some(users)=users {self.core().task_watch_set_allowlist(&project_id,&users)?;}
                R::TaskWatchAllowlist(self.core().task_watch_allowlist(&project_id)?)
            },
            UiCommand::ForgeLogin { .. } => {
                return Err(Failure::other(ui::ErrorClass::Auth, "forge.login.controller_required", "Sign-in requires the authenticated controlling connection."));
            }
            UiCommand::ForgeMutations { .. } | UiCommand::ForgeApprovals { .. } | UiCommand::ForgeProxy { .. }
                | UiCommand::TaskProgress { .. } | UiCommand::TaskSchedules { .. } | UiCommand::TaskCoordination { .. } => {
                return Err(Failure::other(ui::ErrorClass::Auth, "forge.authenticated_caller_required", "Forge operations require authenticated RPC dispatch."));
            }
            UiCommand::CommandsStatus { .. } | UiCommand::AccessRevoke { .. } => {
                return Err(Failure::internal(
                    "rpc_only",
                    "This command is handled by the connection, not the runtime.",
                ));
            }
            _ => return Err(Failure::internal("command_family", "Command was routed to the wrong dispatcher.")),
        })
    }

    async fn execute_workspace(self: &Arc<Self>, command: UiCommand) -> Result<R> {
        Ok(match command {
            UiCommand::ServerInfo => R::ServerInfo(self.current_server_info().await?),
            UiCommand::ServerRescan => {
                self.check_omp_update().await?;
                self.check_bridge_update().await?;
                let runtime = self.clone();
                tokio::spawn(async move {
                    runtime.refresh_model_catalog().await;
                });
                R::ServerRescan(self.probe_server(true).await?)
            }
            UiCommand::OmpInstall => { self.install_omp().await?; R::OmpInstall }
            UiCommand::OmpUpdateCheck => { self.check_omp_update().await?; R::OmpUpdateCheck }
            UiCommand::OmpUpdate => { self.update_omp().await?; R::OmpUpdate }
            UiCommand::OmpUpdatePair => { self.update_omp_pair().await?; R::OmpUpdatePair }
            UiCommand::BridgeUpdateCheck => { self.check_bridge_update().await?; R::BridgeUpdateCheck }
            UiCommand::BridgeUpdate => { self.update_bridge().await?; R::BridgeUpdate }
            UiCommand::CodexUpdateCheck => { self.check_codex_update().await?; R::CodexUpdateCheck }
            UiCommand::CodexUpdate { offer, operation_id } => { self.update_codex(offer, operation_id)?; R::CodexUpdate }
            UiCommand::ClaudeCodeUpdateCheck => { self.check_claude_code_update().await?; R::ClaudeCodeUpdateCheck }
            UiCommand::ClaudeCodeUpdate { offer, operation_id } => { self.update_claude_code(offer, operation_id)?; R::ClaudeCodeUpdate }
            UiCommand::SettingsGet => R::SettingsGet(self.settings().await?),
            UiCommand::PreferencesGet => R::PreferencesGet(self.get_preferences().await?),
            UiCommand::PreferencesApply { request } => R::PreferencesApply(self.apply_preferences(request).await?),
            UiCommand::TaskDispatcher { project_id } => R::TaskDispatcher(self.task_dispatcher_status(&project_id).await?),
            UiCommand::TaskDispatcherStop { project_id } => R::TaskDispatcherStop(self.task_dispatcher_stop_work(&project_id).await?),
            UiCommand::TaskDispatcherResume { project_id, expected_epoch } => R::TaskDispatcherResume(self.task_dispatcher_resume_work(&project_id, expected_epoch).await?),
            UiCommand::SettingsPatch { patch } => {
                R::SettingsPatch(self.patch_settings(patch).await?)
            }
            UiCommand::FsListFolders { path } => {
                R::FsListFolders(self.host.list_folders(&path).await.map_err(host_failure)?)
            }
            UiCommand::ProjectsAdd { source, settings } => {
                R::ProjectsAdd(sources::add_project(self, source, settings).await?)
            }
            UiCommand::ProjectsRetryClone { project_id } => {
                R::ProjectsRetryClone(sources::retry_clone(self, &project_id).await?)
            }
            UiCommand::ProjectsCancelClone { project_id } => {
                sources::cancel_clone(self, &project_id).await?;
                R::ProjectsCancelClone
            }
            UiCommand::ProjectsBranches { project_id } => {
                R::ProjectsBranches(self.project_branches(&project_id).await?)
            }
            UiCommand::ProjectsIcon { project_id } => {
                let project = self.project(&project_id)?;
                let icon = crate::project_icons::project_icon(project, &self.data_dir, self).await;
                R::ProjectsIcon(icon)
            }
            UiCommand::ProjectsIconCache { project_id, asset, replaces_source_hash, removed } => {
                let project = self.project(&project_id)?;
                R::ProjectsIconCache(crate::project_icons::cache_import(project, &self.data_dir, self, asset, replaces_source_hash, removed.unwrap_or(false)).await)
            }
            UiCommand::SourcesLookup { origin, account, repository } => {
                R::SourcesLookup(sources::lookup(self, &origin, &account, &repository).await?)
            }
            _ => return Err(Failure::internal("command_family", "Command was routed to the wrong dispatcher.")),
        })
    }

    async fn execute_thread(self: &Arc<Self>, command: UiCommand) -> Result<R> {
        Ok(match command {
            UiCommand::ThreadsListArchived { before, limit } => {
                let (threads, before) = self
                    .core()
                    .list_archived_threads(before.as_deref(), page_limit(limit))?;
                R::ThreadsListArchived(ui::ArchivedPage {
                    threads: threads
                        .into_iter()
                        .map(|t| self.overlay(t))
                        .collect::<Result<_>>()?,
                    before,
                })
            }
            UiCommand::ThreadsCreate {
                project_id,
                title,
                worktree,
                base,
                settings,
            } => R::ThreadsCreate(
                self.create_thread(project_id.as_deref(), title, worktree, base, settings)
                    .await?,
            ),
            UiCommand::ThreadsHistory {
                thread_id,
                before,
                limit,
            } => {
                let (items, before) = self.transcript_read(move |runtime| {
                    runtime.core().history(&ThreadId::new(thread_id), &before, page_limit(limit))
                }).await??;
                R::ThreadsHistory(ui::HistoryPage { items, before })
            }
            UiCommand::ThreadsBindings {
                thread_id,
                binding_id,
            } => R::ThreadsBindings(self.binding_tree(&thread_id, binding_id)?),
            UiCommand::ThreadsBindingHistory {
                thread_id,
                binding_id,
                before,
                limit,
            } => {
                let (items, before) = self.transcript_read(move |runtime| {
                    runtime.core().binding_history(
                        &ThreadId::new(thread_id),
                        &noli_core::BindingId::new(binding_id),
                        before.as_deref(),
                        page_limit(limit),
                    )
                }).await??;
                R::ThreadsBindingHistory(ui::HistoryPage { items, before })
            }
            UiCommand::ThreadsBranch {
                thread_id,
                entry_id,
            } => R::ThreadsBranch(self.branch(&thread_id, entry_id).await?),
            UiCommand::ThreadsRename { thread_id, title } => {
                let title = title.trim().to_owned();
                if title.is_empty() {
                    return Err(Failure::input("empty_title", "Enter a title."));
                }
                R::ThreadsRename(
                    self.decide_thread(&thread_id, DecidedEvent::ThreadRenamed { title })
                        .await?,
                )
            }
            UiCommand::ThreadsDismissTasks { thread_id, binding_id, tasks } => {
                R::ThreadsDismissTasks(self.decide_thread(
                    &thread_id,
                    DecidedEvent::ThreadTasksDismissed {
                        binding_id: noli_core::BindingId::new(binding_id),
                        tasks,
                    },
                ).await?)
            }
            UiCommand::ThreadsArchive { thread_id } => {
                // Acknowledged once the decision is durable: the agent stops
                // and the shells hang up in the background.
                let summary = self
                    .decide_thread(&thread_id, DecidedEvent::ThreadArchived)
                    .await?;
                drop(self.close_thread_terminals(&thread_id));
                R::ThreadsArchive(summary)
            }
            UiCommand::ThreadsDelete { thread_id } => {
                let stopped = self.delete_thread(&thread_id).await?;
                let terminals = self.close_thread_terminals(&thread_id);
                let runtime = self.clone();
                tokio::spawn(async move {
                    // Nothing may still run in the worktree when it is removed.
                    let _ = terminals.await;
                    let _ = stopped.await;
                    if let Err(error) = runtime.cleanup_deleted_worktree(&thread_id).await {
                        tracing::warn!(thread_id = %thread_id, error = %error, "deleted thread worktree cleanup failed; automatic cleanup will retry");
                    }
                });
                R::ThreadsDelete
            }
            UiCommand::ThreadsUnarchive { thread_id } => {
                let summary = self.decide_thread(&thread_id, DecidedEvent::ThreadUnarchived).await?;
                // Change broadcasts skipped archived owners; re-read this one.
                self.reactor.eligibility_changed(&thread_id);
                R::ThreadsUnarchive(summary)
            }
            UiCommand::ThreadsSettle { thread_id } => R::ThreadsSettle(
                self.decide_thread(
                    &thread_id,
                    DecidedEvent::ThreadSettled {
                        reason: ui::SettleReason::Manual,
                    },
                )
                .await?,
            ),
            UiCommand::ThreadsCancelFinish { thread_id, request_id } => R::ThreadsCancelFinish(
                self.cancel_thread_finish(&thread_id, &request_id).await?,
            ),
            UiCommand::ThreadsApproveOpen { thread_id, request_id } => R::ThreadsApproveOpen(
                self.approve_thread_open(&thread_id, &request_id).await?,
            ),
            UiCommand::ThreadsDismissOpen { thread_id, request_id } => R::ThreadsDismissOpen(
                self.dismiss_thread_open(&thread_id, &request_id).await?,
            ),
            UiCommand::ThreadsUnsettle { thread_id } => R::ThreadsUnsettle(
                self.decide_thread(&thread_id, DecidedEvent::ThreadUnsettled { by_user: true })
                    .await?,
            ),
            UiCommand::ThreadsSnooze {
                thread_id,
                until_ms,
            } => {
                if until_ms <= crate::reactor::now_ms() || until_ms > 8_640_000_000_000_000 {
                    return Err(Failure::input(
                        "invalid_snooze_time",
                        "Choose a future snooze time within the JavaScript Date range.",
                    ));
                }
                R::ThreadsSnooze(
                    self.decide_thread(&thread_id, DecidedEvent::ThreadSnoozed { until_ms })
                        .await?,
                )
            }
            UiCommand::ThreadsUnsnooze { thread_id } => R::ThreadsUnsnooze(
                self.decide_thread(&thread_id, DecidedEvent::ThreadUnsnoozed)
                    .await?,
            ),
            UiCommand::ThreadsSetAutoSettle { thread_id, enabled } => R::ThreadsSetAutoSettle(
                self.decide_thread(&thread_id, DecidedEvent::ThreadAutoSettleSet { enabled })
                    .await?,
            ),
            UiCommand::ThreadsLinkChange {
                thread_id,
                reference,
            } => R::ThreadsLinkChange(sources::link_change(self, &thread_id, &reference).await?),
            UiCommand::ThreadsUnlinkChange {
                thread_id,
                forge,
                host,
                repository,
                number,
            } => R::ThreadsUnlinkChange(
                self.decide_thread(
                    &thread_id,
                    DecidedEvent::ChangeUnlinked {
                        forge,
                        host,
                        repository,
                        number,
                    },
                )
                .await?,
            ),
            UiCommand::ThreadsRefreshRemote { thread_id } => {
                self.reactor.refresh_thread(self, &thread_id, true).await?;
                R::ThreadsRefreshRemote(self.summary(&thread_id)?)
            }
            UiCommand::ThreadsMarkRead { thread_id } => R::ThreadsMarkRead(
                self.decide_thread(&thread_id, DecidedEvent::ThreadRead)
                    .await?,
            ),
            UiCommand::ThreadsResolveAttention { thread_id } => R::ThreadsResolveAttention(
                self.decide_thread(&thread_id, DecidedEvent::AttentionCleared)
                    .await?,
            ),
            _ => return Err(Failure::internal("command_family", "Command was routed to the wrong dispatcher.")),
        })
    }

    async fn execute_agent(self: &Arc<Self>, command: UiCommand) -> Result<R> {
        Ok(match command {
            UiCommand::AttachmentsRead { thread_id, attachment_id, offset } =>
                R::AttachmentsRead(self.read_attachment(&thread_id, &attachment_id, offset).await?),
            UiCommand::OmpSyncIdentity => R::OmpSyncIdentity(
                serde_json::to_value(self.native_settings.identity().await.map_err(|message| Failure::internal("sync.identity", message))?)
                    .map_err(|_| Failure::internal("sync.identity", "Cannot encode sync identity."))?,
            ),
            UiCommand::OmpSyncExchange { .. } => return Err(Failure::other(ui::ErrorClass::Auth, "sync.mesh_required", "Settings exchange requires authenticated mesh dispatch.")),
            UiCommand::OmpControl { profile, request } =>
                R::OmpControl(self.native_control(&profile, request).await?),
            UiCommand::SessionNative { thread_id, action } =>
                R::SessionNative(self.native_session(&thread_id, action).await?),
            UiCommand::TerminalOpen {
                thread_id,
                cols,
                rows,
                shell_integration,
            } => {
                let id = ThreadId::new(&thread_id);
                let refused = |summary: &ui::ThreadSummary| (summary.state == ui::ThreadState::Archived)
                    .then(|| Failure::conflict("thread_archived", "This thread is archived."));
                let mut attempts = 0;
                // Shell-integration files are written here, never under the gate.
                // An open that fails before spawning leaves its secret file for
                // the next server start to remove (`shell_integration::install`).
                let mut prepared = {
                    let terminals = self.terminals.clone();
                    tokio::task::spawn_blocking(move || terminals.prepare(shell_integration))
                        .await
                        .map_err(|e| Failure::internal("terminal.task", e.to_string()))?
                };
                let opened = loop {
                    let mut summary = self.core().thread(&id)?;
                    if let Some(error) = refused(&summary) { return Err(error); }
                    let ready = if summary.workspace.kind == ui::WorkspaceKind::Worktree {
                        let runtime = self.clone();
                        let checked = summary.clone();
                        tokio::task::spawn_blocking(move || runtime.worktree_ready(&checked)).await
                            .map_err(|e| Failure::internal("terminal.task", e.to_string()))??
                    } else { false };
                    if !ready {
                        if summary.workspace.kind == ui::WorkspaceKind::Worktree {
                            // A missing checkout waits for an earlier mutation,
                            // but neither this lock nor the terminal gate owns Git.
                            let supervisor = self.supervisor(&thread_id);
                            { let _action = supervisor.action.lock().await; }
                            let checked = id.clone();
                            summary = self.queue_core(move |core| core.thread(&checked)).await?;
                            if let Some(error) = refused(&summary) { return Err(error); }
                        }
                        // Launches and terminals join the same restoration owner.
                        self.restore_workspace(&summary).await?;
                    }
                    // The gate orders the final check and the PTY's
                    // registration with worktree cleanup, whose removal claim
                    // is inserted only under it: a claimed worktree is refused
                    // here. Nothing slow runs under it: a worktree removed or
                    // being populated meanwhile, or a changed workspace, is
                    // restored again after releasing it.
                    let gate = self.terminal_gate.lock().await;
                    let current = self.core().thread(&id)?;
                    if let Some(error) = refused(&current) { return Err(error); }
                    if current.workspace != summary.workspace || !self.worktree_ready(&current)? {
                        drop(gate);
                        attempts += 1;
                        if attempts == 3 {
                            return Err(Failure::conflict("terminal.workspace_changed", "The thread workspace changed while opening the terminal. Try again."));
                        }
                        continue;
                    }
                    let terminals = self.terminals.clone();
                    let path = self.omp_path.clone();
                    let cwd = std::path::PathBuf::from(&current.workspace.path);
                    let thread = thread_id.clone();
                    let prepared = prepared.take();
                    // Retained gate hold: forking the shell is bounded (no
                    // wait on the child, no file writes).
                    break tokio::task::spawn_blocking(move || {
                        terminals.open(&thread, &cwd, path.as_ref(), cols, rows, prepared)
                    })
                    .await
                    .map_err(|e| Failure::internal("terminal.task", e.to_string()))??;
                };
                // Archive and delete record their decision, then detach the
                // thread's terminals without this gate. Re-reading after
                // registration means one of the two always sees the other.
                let refusal = match self.core().thread(&id) {
                    Ok(summary) => refused(&summary),
                    Err(error) => Some(error.into()),
                };
                if let Some(error) = refusal {
                    let closing = self.terminals.detach(&opened.terminal_id);
                    let terminals = self.terminals.clone();
                    drop(tokio::task::spawn_blocking(move || terminals.stop_closing(closing)));
                    return Err(error);
                }
                R::TerminalOpen(opened)
            }
            UiCommand::TerminalWrite {
                terminal_id,
                sequence,
                data,
            } => {
                let terminals = self.terminals.clone();
                let written = tokio::task::spawn_blocking(move || {
                    terminals.write(&terminal_id, sequence, &data)
                })
                .await
                .map_err(|e| Failure::internal("terminal.task", e.to_string()))??;
                R::TerminalWrite(written)
            }
            UiCommand::TerminalInterrupt {
                terminal_id,
                sequence,
            } => {
                let terminals = self.terminals.clone();
                let written = tokio::task::spawn_blocking(move || {
                    terminals.interrupt(&terminal_id, sequence)
                })
                .await
                .map_err(|e| Failure::internal("terminal.task", e.to_string()))??;
                R::TerminalInterrupt(written)
            }
            UiCommand::TerminalResize {
                terminal_id,
                cols,
                rows,
            } => {
                let terminals = self.terminals.clone();
                tokio::task::spawn_blocking(move || terminals.resize(&terminal_id, cols, rows))
                    .await
                    .map_err(|e| Failure::internal("terminal.task", e.to_string()))??;
                R::TerminalResize
            }
            UiCommand::TerminalClose { terminal_id } => {
                let terminals = self.terminals.clone();
                tokio::task::spawn_blocking(move || terminals.close(&terminal_id))
                    .await
                    .map_err(|e| Failure::internal("terminal.task", e.to_string()))??;
                R::TerminalClose
            }
            UiCommand::TerminalRead { terminal_id, after } => {
                let terminals = self.terminals.clone();
                R::TerminalRead(tokio::task::spawn_blocking(move || terminals.read(&terminal_id, after))
                    .await
                    .map_err(|e| Failure::internal("terminal.task", e.to_string()))??)
            }
            UiCommand::AgentsList {
                thread_id,
                persisted,
            } => R::AgentsList(self.agents_list(&thread_id, persisted).await?),
            UiCommand::AgentsOutput {
                thread_id,
                agent_id,
                offset,
                limit,
            } => R::AgentsOutput(
                self.agents_output(&thread_id, agent_id, offset, limit)
                    .await?,
            ),
            UiCommand::AgentsSteer {
                thread_id,
                agent_id,
                text,
            } => {
                match self
                    .child_action(
                        &thread_id,
                        noli_protocol::Operation::AgentsSteer { agent_id, text },
                    )
                    .await?
                {
                    noli_protocol::OperationResult::AgentsQueued { queued } => {
                        R::AgentsSteer(queued)
                    }
                    _ => {
                        return Err(Failure::internal(
                            "adapter_result",
                            "Expected queue acknowledgement",
                        ));
                    }
                }
            }
            UiCommand::AgentsFollowUp {
                thread_id,
                agent_id,
                text,
            } => {
                match self
                    .child_action(
                        &thread_id,
                        noli_protocol::Operation::AgentsFollowUp { agent_id, text },
                    )
                    .await?
                {
                    noli_protocol::OperationResult::AgentsQueued { queued } => {
                        R::AgentsFollowUp(queued)
                    }
                    _ => {
                        return Err(Failure::internal(
                            "adapter_result",
                            "Expected queue acknowledgement",
                        ));
                    }
                }
            }
            UiCommand::AgentsTurn {
                thread_id,
                agent_id,
                text,
                agent,
            } => {
                match self
                    .child_action(
                        &thread_id,
                        noli_protocol::Operation::AgentsTurn {
                            agent_id,
                            text,
                            agent,
                        },
                    )
                    .await?
                {
                    noli_protocol::OperationResult::AgentsTurn { turn } => R::AgentsTurn(turn),
                    _ => {
                        return Err(Failure::internal(
                            "adapter_result",
                            "Expected child turn result",
                        ));
                    }
                }
            }
            UiCommand::AgentsKill {
                thread_id,
                agent_id,
            } => {
                match self
                    .child_action(
                        &thread_id,
                        noli_protocol::Operation::AgentsKill { agent_id },
                    )
                    .await?
                {
                    noli_protocol::OperationResult::AgentsKill { kill } => R::AgentsKill(kill),
                    _ => {
                        return Err(Failure::internal(
                            "adapter_result",
                            "Expected kill acknowledgement",
                        ));
                    }
                }
            }
            UiCommand::JobsCancel { thread_id, job_id } => {
                match self
                    .child_action(&thread_id, noli_protocol::Operation::CancelJob { job_id })
                    .await?
                {
                    noli_protocol::OperationResult::JobCancelled { cancelled } => {
                        R::JobsCancel(noli_ui_api::JobCancelled { cancelled })
                    }
                    _ => {
                        return Err(Failure::internal(
                            "adapter_result",
                            "Expected job cancellation result",
                        ));
                    }
                }
            }

            _ => return Err(Failure::internal("command_family", "Command was routed to the wrong dispatcher.")),
        })
    }

    async fn execute_task(self: &Arc<Self>, command: UiCommand) -> Result<R> {
        Ok(match command {
            UiCommand::TasksStart { request } => R::TasksStart(self.task_start(request).await?),
            UiCommand::TasksResume { project_id, attempt_id } => R::TasksResume(self.task_resume(&project_id, &attempt_id).await?),
            UiCommand::TasksCompensate { project_id, attempt_id } => R::TasksCompensate(self.task_compensate(&project_id, &attempt_id).await?),
            UiCommand::TasksList { project_id, issue } => R::TasksList(self.task_list(&project_id, &issue).await?),
            UiCommand::TaskAttemptStatus { attempt_id } => R::TaskAttemptStatus(self.task_attempt_status(&attempt_id)?),
            UiCommand::TaskAttemptHistory { request } => R::TaskAttemptHistory(self.task_attempt_history(request).await?),
            UiCommand::TaskAttemptStop { request } => R::TaskAttemptStop(self.task_attempt_stop(request).await?),
            UiCommand::TaskHandoff { request } => R::TaskHandoff(self.task_handoff(request).await?),
            UiCommand::TaskHandoffRecord { handoff, destination_machine_id } => {
                self.task_handoff_receive(handoff, &destination_machine_id).await?;
                R::TaskHandoffRecord
            }
            UiCommand::TaskContinue { request } => R::TaskContinue(self.task_continue(request).await?),
            UiCommand::TaskAcceptanceObserve { request } => R::TaskAcceptanceObserve(self.task_acceptance_observe(request).await?),
            _ => return Err(Failure::internal("command_family", "Command was routed to the wrong dispatcher.")),
        })
    }

    async fn execute_session(self: &Arc<Self>, command: UiCommand) -> Result<R> {
        Ok(match command {
            UiCommand::TurnsSend {
                thread_id,
                turn_id,
                text,
                context_source,
                images,
                delivery,
            } => R::TurnsSend(self.send_context(&thread_id, turn_id, text, context_source, images, delivery).await?),
            UiCommand::TurnsCancel { thread_id, turn_id } => R::TurnsCancel(self.cancel_turn(&thread_id, &turn_id).await?),
            UiCommand::TurnsInterrupt { thread_id } => {
                self.interrupt(&thread_id).await?;
                R::TurnsInterrupt
            }
            UiCommand::QueuedAdd { thread_id, id, text, context_source, images } => {
                R::QueuedAdd(self.queued_add(&thread_id, id, text, context_source, images).await?)
            }
            UiCommand::QueuedEdit { thread_id, id, expected_revision, text, context_source, images } => {
                self.queued_edit(&thread_id, &id, expected_revision, text, context_source, images).await?;
                R::QueuedEdit
            }
            UiCommand::QueuedMove { thread_id, id, expected_revision, before_id } => {
                self.queued_move(&thread_id, &id, expected_revision, before_id).await?;
                R::QueuedMove
            }
            UiCommand::QueuedRemove { thread_id, id, expected_revision } => {
                self.queued_remove(&thread_id, &id, expected_revision).await?;
                R::QueuedRemove
            }
            UiCommand::QueuedSteer { thread_id, id, expected_revision, turn_id } => {
                R::QueuedSteer(self.queued_steer(&thread_id, &id, expected_revision, turn_id).await?)
            }
            UiCommand::QueuedResume { thread_id } => {
                self.queued_resume(&thread_id).await?;
                R::QueuedResume
            }
            UiCommand::InputsAnswer {
                thread_id,
                request_id,
                answer,
            } => {
                self.answer(&thread_id, request_id, answer).await?;
                R::InputsAnswer
            }
            UiCommand::InputsActivity { thread_id, request_id, answers } => {
                self.input_activity(&thread_id, request_id, answers).await?;
                R::InputsActivity
            }
            UiCommand::SessionCommands { thread_id } => {
                R::SessionCommands(self.commands(&thread_id).await?)
            }
            UiCommand::SessionSetModel {
                thread_id,
                model,
                profile,
            } => {
                self.set_session(&thread_id, Some(model), None, None, profile)
                    .await?;
                R::SessionSetModel
            }
            UiCommand::SessionSetThinking { thread_id, level } => {
                self.set_session(&thread_id, None, Some(level), None, None)
                    .await?;
                R::SessionSetThinking
            }
            UiCommand::SessionSetAutoCompaction { thread_id, enabled } => {
                self.set_auto_compaction(&thread_id, enabled).await?;
                R::SessionSetAutoCompaction
            }
            UiCommand::SessionSetExtendedContext { thread_id, enabled } => {
                self.set_extended_context(&thread_id, enabled).await?;
                R::SessionSetExtendedContext
            }
            UiCommand::SessionSetPrewalk { thread_id, prewalk } => {
                self.set_prewalk(&thread_id, prewalk).await?;
                R::SessionSetPrewalk
            }
            UiCommand::SessionSetApproval {
                thread_id,
                approval,
            } => {
                self.set_session(&thread_id, None, None, Some(approval), None)
                    .await?;
                R::SessionSetApproval
            }
            UiCommand::SessionCompact { thread_id } => {
                self.compact(&thread_id).await?;
                R::SessionCompact
            }
            UiCommand::SessionHandoff { thread_id } => {
                self.handoff(&thread_id).await?;
                R::SessionHandoff
            }
            UiCommand::SessionStop { thread_id } => {
                self.stop(&thread_id).await?;
                R::SessionStop
            }
            _ => return Err(Failure::internal("command_family", "Command was routed to the wrong dispatcher.")),
        })
    }

    async fn execute_git(self: &Arc<Self>, command: UiCommand) -> Result<R> {
        Ok(match command {
            UiCommand::WorkspaceSearchFiles { thread_id, query } => {
                // Core's path may be an isolated worktree or a projectless root;
                // autocomplete must neither start an agent nor restore a workspace.
                let path = self.core().thread(&ThreadId::new(&thread_id))?.workspace.path;
                let result = tokio::task::spawn_blocking(move || {
                    crate::workspace::search_files(std::path::Path::new(&path), &query)
                })
                .await
                .map_err(|error| Failure::internal("workspace.search_task", error.to_string()))??;
                R::WorkspaceSearchFiles(result)
            }
            UiCommand::WorkspaceDiff { thread_id, path } => {
                R::WorkspaceDiff(self.workspace_diff(&thread_id, &path).await?)
            }
            UiCommand::WorkspaceCommit { thread_id } => {
                self.commit_workspace(&thread_id).await?;
                R::WorkspaceCommit
            }
            UiCommand::WorkspaceGit { thread_id } => {
                R::WorkspaceGit(self.workspace_git_state(&thread_id).await?)
            }
            UiCommand::WorkspaceRefreshGit { thread_id } => {
                R::WorkspaceRefreshGit(self.refresh_workspace_git(&thread_id).await?)
            }
            UiCommand::WorkspaceGitAction { thread_id, request } => {
                // Keep this large cold mutation future out of every command's poll frame.
                R::WorkspaceGitAction(Box::pin(self.git_action(&thread_id, request, None)).await?)
            }
            UiCommand::WorkspaceConfigureForge { thread_id, remote, forge, web_url } => {
                R::WorkspaceConfigureForge(self.configure_forge(&thread_id, &remote, forge, &web_url).await?)
            }
            _ => return Err(Failure::internal("command_family", "Command was routed to the wrong dispatcher.")),
        })
    }

    /// Makes a put-away thread's terminals unreachable at once, then stops
    /// their shells on the blocking pool. Callers record their decision
    /// first; `terminal.open` re-reads the thread after registering, so no
    /// shell outlives the thread. No gate is taken, so acknowledgments never
    /// wait behind worktree cleanup.
    pub(crate) fn close_thread_terminals(&self, thread: &str) -> tokio::task::JoinHandle<()> {
        let closing = self.terminals.detach_thread(thread);
        let terminals = self.terminals.clone();
        tokio::task::spawn_blocking(move || terminals.stop_closing(closing))
    }
}

/// A page size: absent means, and anything larger is capped at,
/// [`MAX_HISTORY_PAGE`].
fn page_limit(limit: Option<u32>) -> u32 {
    limit.map_or(MAX_HISTORY_PAGE, |l| l.clamp(1, MAX_HISTORY_PAGE))
}

#[cfg(test)]
#[allow(clippy::expect_used)]
mod tests {
    use std::time::Duration;

    use noli_adapter_fake::FakeAgent;
    use noli_core::{CommandId, Core, JournalEntry, JournalFilter};

    use super::*;
    use crate::runtime::{RuntimeConfig, ServerIdentity};
    use crate::secrets::FileStore;

    #[test]
    fn skill_workflows_remain_server_admin_ephemeral_commands() {
        // omp.control is authorized by RPC before Runtime dispatch, for both
        // local and authenticated mesh callers. Uploads must never become
        // journal payloads, and browsing private skill files also needs Admin.
        for workflow in ["skills.list", "skills.operations", "skills.detail", "skills.file", "skills.upload.begin", "skills.upload.chunk", "skills.upload.finish", "skills.install", "skills.enable", "skills.disable", "skills.remove"] {
            let command = UiCommand::OmpControl {
                profile: "target-machine-profile".into(),
                request: ui::NativeControlRequest::Workflow { workflow: workflow.into(), parameters: Default::default(), confirmed: true },
            };
            let meta = command.meta();
            assert_eq!(meta.scope, ui::Scope::Admin, "{workflow}");
            assert_eq!(meta.effect, ui::Effect::Ephemeral, "{workflow}");
            assert_eq!(meta.target, ui::Target::Server, "{workflow}");
        }
    }

    struct Fixture {
        runtime: Arc<Runtime>,
        dir: tempfile::TempDir,
    }

    #[derive(Debug)]
    struct CleanSetupLauncher;
    #[async_trait::async_trait]
    impl noli_adapter_omp::Launcher for CleanSetupLauncher {
        async fn launch(&self, command: noli_adapter_omp::LaunchCommand) -> std::result::Result<tokio::process::Child, noli_protocol::AgentError> {
            assert!(!command.args.iter().any(|arg| arg == "--eval"), "setup must not launch an importer");
            let plugin = command.args.iter().position(|arg| arg == "plugin").unwrap();
            let output = if command.args[plugin + 1] == "install" {
                let path = &command.args[plugin + 2];
                std::fs::write(command.working_dir.join("setup-plugin.json"), serde_json::to_vec(&serde_json::json!({"npm":[{"name":"omp-noli","enabled":true,"path":path}]})).unwrap()).unwrap();
                "{}".to_owned()
            } else {
                assert_eq!(command.args[plugin + 1], "list");
                std::fs::read_to_string(command.working_dir.join("setup-plugin.json")).unwrap()
            };
            Ok(crate::test_support::printing(&output).stdout(std::process::Stdio::piped()).stderr(std::process::Stdio::piped()).spawn().unwrap())
        }
    }
    #[tokio::test]
    async fn clean_setup_creates_private_environment_without_importing_credentials() {
        let f = fixture_with_launcher(Arc::new(CleanSetupLauncher));
        let selected = f.runtime.omp_setup.managed.selection().unwrap();
        let release = crate::bridge_updates::Active { version:selected.bridge_version, commit:selected.bridge_commit }.directory(f.dir.path()).unwrap();
        crate::paths::create_private_dir(&release).unwrap();
        let result = f.runtime.ensure_automatic_onboarding().await.unwrap();
        assert_eq!(result["completion"], true);
        let profile = result["profile"].as_str().unwrap();
        let paths = f.runtime.omp_setup.managed.profile_paths(profile).unwrap();
        assert!(!paths.agent_dir.join(".env").exists());
        assert!(f.runtime.gateway.auth().unwrap().list().await.unwrap().is_empty());
        crate::paths::write_atomic(&paths.agent_dir.join("private-setting.json"), b"{\"keep\":true}", 0o600).unwrap();
        assert_eq!(f.runtime.ensure_automatic_onboarding().await.unwrap()["profile"], profile);
        assert_eq!(std::fs::read(paths.agent_dir.join("private-setting.json")).unwrap(), b"{\"keep\":true}");
        assert!(f.runtime.onboarding_control(profile, "onboarding.import", &Default::default(), false).await.is_err());
        f.runtime.shutdown().await;
    }

    fn fixture() -> Fixture {
        fixture_with_launcher(Arc::new(noli_adapter_omp::LocalLauncher {
            binary: Some("/nonexistent/noli-test-omp".into()),
            path: None,
        }))
    }

    fn fixture_with_launcher(launcher: Arc<dyn noli_adapter_omp::Launcher>) -> Fixture {
        make_fixture(launcher, Arc::new(|_| Arc::new(FakeAgent::new())))
    }

    fn fixture_with_agent(
        launcher: Arc<dyn noli_adapter_omp::Launcher>,
        agent: Arc<FakeAgent>,
    ) -> Fixture {
        make_fixture(
            launcher,
            Arc::new(move |_| agent.clone() as Arc<dyn noli_protocol::Agent>),
        )
    }

    fn make_fixture(
        launcher: Arc<dyn noli_adapter_omp::Launcher>,
        factory: crate::runtime::AgentFactory,
    ) -> Fixture {
        make_fixture_live(launcher, factory, Arc::new(|_, _| {}))
    }

    fn make_fixture_live(
        launcher: Arc<dyn noli_adapter_omp::Launcher>,
        factory: crate::runtime::AgentFactory,
        live: crate::runtime::LiveSink,
    ) -> Fixture {
        let dir = tempfile::tempdir().expect("tempdir");
        let core = Arc::new(Core::open(&dir.path().join("noli.db")).expect("core"));
        let secrets = Arc::new(FileStore::new(dir.path().join("secrets.json")));
        let config = RuntimeConfig {
            identity: ServerIdentity {
                server_id: "test-server".into(),
                server_version: "0.0.0".into(),
                started_ms: 0,
            },
            data_dir: dir.path().to_owned(),
            host: noli_host::Host::local(),
            launcher,
            omp_path: None,
            secrets: secrets.clone(),
            live,
        };
        let runtime = Runtime::with_factory(core, config, factory).expect("runtime");
        Fixture {
            runtime,
            dir,
        }
    }

    #[tokio::test]
    async fn queued_commands_dispatch_and_snapshots_read_the_durable_queue() {
        let f = fixture();
        let R::ThreadsCreate(thread) = f.runtime.execute(UiCommand::ThreadsCreate {
            project_id: None, title: None, worktree: false, base: None, settings: settings(),
        }).await.unwrap() else { panic!("thread"); };
        let id = ThreadId::new(&thread.id);
        let first = ui::QueuedMessage {
            id: "first".into(), text: "First".into(), context_source: None, images: vec![],
            created_ms: 1, updated_ms: 1,
        };
        f.runtime.core().decide(&id, &[
            DecidedEvent::QueuedMessageAdded { message: first.clone() },
            DecidedEvent::MessageQueueHeld { reason: ui::QueueHold::Restarted },
        ]).unwrap();
        let R::QueuedAdd(accepted) = f.runtime.execute(UiCommand::QueuedAdd {
            thread_id: thread.id.clone(), text: "Second".into(),
            id: uuid::Uuid::now_v7().to_string(),
            context_source: Some("Second".into()), images: vec![],
        }).await.unwrap() else { panic!("queued.add"); };
        let queue = f.runtime.thread_snapshot(&thread.id).unwrap().queued;
        assert_eq!(queue.items.len(), 2);
        assert_eq!(queue.items[0], first);
        assert_eq!(queue.items[1].id, accepted.id);
        assert_eq!(queue.items[1].context_source.as_deref(), Some("Second"));
        assert_eq!(queue.held, Some(ui::QueueHold::Restarted));

        assert!(matches!(f.runtime.execute(UiCommand::QueuedEdit {
            thread_id: thread.id.clone(), id: accepted.id.clone(), text: "Edited".into(),
            expected_revision: f.runtime.thread_snapshot(&thread.id).unwrap().queued.revision,
            context_source: None, images: vec![],
        }).await.unwrap(), R::QueuedEdit));
        assert!(matches!(f.runtime.execute(UiCommand::QueuedMove {
            thread_id: thread.id.clone(), id: accepted.id.clone(), before_id: Some(first.id.clone()),
            expected_revision: f.runtime.thread_snapshot(&thread.id).unwrap().queued.revision,
        }).await.unwrap(), R::QueuedMove));
        let queue = f.runtime.thread_snapshot(&thread.id).unwrap().queued;
        assert_eq!(queue.items[0].id, accepted.id);
        assert_eq!(queue.items[0].text, "Edited");
        assert_eq!(queue.items[0].context_source, None);
        assert_eq!(queue.items[1], first);
        assert_eq!(Core::open(&f.dir.path().join("noli.db")).unwrap().message_queue(&id).unwrap(), queue);

        let error = f.runtime.execute(UiCommand::QueuedSteer {
            thread_id: thread.id.clone(), id: accepted.id.clone(), expected_revision: queue.revision, turn_id: uuid::Uuid::now_v7().to_string(),
        }).await.unwrap_err().to_ui("");
        assert_eq!(error.code, "turn_not_running");
        assert_eq!(f.runtime.thread_snapshot(&thread.id).unwrap().queued, queue);
        for message in &queue.items {
            assert!(matches!(f.runtime.execute(UiCommand::QueuedRemove {
                thread_id: thread.id.clone(), id: message.id.clone(), expected_revision: f.runtime.thread_snapshot(&thread.id).unwrap().queued.revision,
            }).await.unwrap(), R::QueuedRemove));
        }
        assert!(matches!(f.runtime.execute(UiCommand::QueuedResume {
            thread_id: thread.id.clone(),
        }).await.unwrap(), R::QueuedResume));
        assert!(f.runtime.thread_snapshot(&thread.id).unwrap().queued.items.is_empty());
        let error = f.runtime.execute(UiCommand::QueuedRemove {
            thread_id: thread.id.clone(), id: accepted.id, expected_revision: f.runtime.thread_snapshot(&thread.id).unwrap().queued.revision,
        }).await.unwrap_err().to_ui("");
        assert_eq!(error.code, "queued.gone");
    }

    /// #278: `server.info` is a pure read and never waits for a Core commit. The journal hook
    /// runs inside the commit with the Core connection lock held, as the commit's WAL sync does.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn server_info_answers_while_a_core_commit_holds_the_writer() {
        let f = fixture();
        assert!(matches!(f.runtime.execute(UiCommand::ServerInfo).await, Ok(R::ServerInfo(_))));
        let (entered_tx, entered) = std::sync::mpsc::channel();
        let (release, release_rx) = std::sync::mpsc::channel::<()>();
        let gate = std::sync::Mutex::new(Some((entered_tx, release_rx)));
        f.runtime.core().set_journal_hook(Arc::new(move |_: &[JournalEntry]| {
            if let Some((entered, release)) = gate.lock().unwrap().take() {
                entered.send(()).unwrap();
                // Bounded: a regression fails the latency assertion instead of hanging.
                let _ = release.recv_timeout(Duration::from_secs(2));
            }
        }));
        let core = f.runtime.core().clone();
        let settings = core.settings().unwrap().0;
        let writer = std::thread::spawn(move || core.apply(None, &CommandId::generate(), vec![DecidedEvent::SettingsChanged { settings }], Vec::new()));
        entered.recv_timeout(Duration::from_secs(5)).expect("the commit holds the Core writer");

        let started = std::time::Instant::now();
        let info = f.runtime.execute(UiCommand::ServerInfo).await;
        let elapsed = started.elapsed();
        let _ = release.send(());
        writer.join().unwrap().unwrap();
        assert!(matches!(info, Ok(R::ServerInfo(_))), "server.info: {info:?}");
        assert!(elapsed < Duration::from_millis(100), "server.info waited {elapsed:?} behind a held Core commit");
    }

    /// #278: the refresh itself runs on the blocking pool. Another thread holds the `server`
    /// watch, which stalls the refresh; run inline, it would stop the only worker until released.
    #[tokio::test(flavor = "current_thread")]
    async fn server_info_refresh_keeps_a_single_worker_runtime_running() {
        let f = fixture();
        assert!(matches!(f.runtime.execute(UiCommand::ServerInfo).await, Ok(R::ServerInfo(_))));
        let (entered_tx, entered) = std::sync::mpsc::channel();
        let (release, release_rx) = std::sync::mpsc::channel::<()>();
        let runtime = f.runtime.clone();
        let holder = std::thread::spawn(move || {
            let held = runtime.server_info.borrow();
            entered_tx.send(()).unwrap();
            // Bounded: a regression fails the ticker assertion instead of hanging.
            let _ = release_rx.recv_timeout(Duration::from_secs(2));
            drop(held);
        });
        entered.recv_timeout(Duration::from_secs(5)).expect("the watch is held");

        let runtime = f.runtime.clone();
        let info = tokio::spawn(async move { runtime.execute(UiCommand::ServerInfo).await });
        let started = std::time::Instant::now();
        for _ in 0..10 { tokio::time::sleep(Duration::from_millis(10)).await; }
        let elapsed = started.elapsed();
        let held = !info.is_finished();
        let _ = release.send(());
        holder.join().unwrap();
        let info = info.await.unwrap();
        assert!(matches!(info, Ok(R::ServerInfo(_))), "server.info: {info:?}");
        assert!(elapsed < Duration::from_millis(500), "the async worker stalled for {elapsed:?} while the refresh waited");
        assert!(held, "the refresh must still be waiting for the held watch");
    }

    #[tokio::test]
    async fn workspace_file_search_uses_core_thread_root_without_agent_or_restore() {
        let f = fixture();
        let root = f.dir.path().canonicalize().expect("root");
        let project = noli_core::ProjectId::new("search-project");
        f.runtime.core().decide(&ThreadId::new("search-thread"), &[
            DecidedEvent::ProjectAdded {
                project_id: project.clone(), name: "project".into(),
                path: root.join("checkout").to_string_lossy().into_owned(),
                is_git: true, default_branch: None,
            },
        ]).expect("project");
        std::fs::create_dir(root.join("checkout")).expect("checkout");
        std::fs::write(root.join("checkout/wrong.txt"), "wrong checkout").expect("file");
        for (id, project_id, kind) in [
            ("isolated", Some(project), ui::WorkspaceKind::Worktree),
            ("projectless", None, ui::WorkspaceKind::Temporary),
        ] {
            let path = root.join(id);
            std::fs::create_dir(&path).expect("workspace");
            std::fs::write(path.join("My notes.md"), "file content").expect("file");
            f.runtime.core().decide(&ThreadId::new(id), &[
                DecidedEvent::ThreadCreated {
                    project_id, title: id.into(),
                    workspace: ui::Workspace { kind, path: path.to_string_lossy().into_owned(), branch: None, base: None },
                    settings: settings(),
                },
            ]).expect("thread");
            let command = || UiCommand::WorkspaceSearchFiles { thread_id: id.into(), query: "notes".into() };
            // The walk has a 200 ms wall-clock budget: a runtime stalled
            // during it returns what it found so far, marked truncated. That
            // is still only matches; ask again until the walk completes (#274).
            let deadline = std::time::Instant::now() + Duration::from_secs(60);
            let result = loop {
                let R::WorkspaceSearchFiles(result) = f.runtime.execute(command()).await.expect("search") else { panic!("search result"); };
                if !result.truncated { break result; }
                assert!(result.paths.iter().all(|path| path == "My notes.md"), "{result:?}");
                assert!(std::time::Instant::now() < deadline, "the search never completed: {result:?}");
            };
            assert_eq!(result.paths, ["My notes.md"]);
            assert_eq!(f.runtime.live(id).process, ui::ProcessState::NotRunning);
            assert!(f.runtime.core().bindings(&ThreadId::new(id)).expect("bindings").is_empty());
            std::fs::remove_file(path.join("My notes.md")).expect("cleanup owned test file");
            std::fs::remove_dir(&path).expect("cleanup owned test root");
            let error = f.runtime.execute(command()).await.expect_err("missing workspace").to_ui("test");
            assert_eq!(error.code, "workspace.search_unavailable");
            assert!(!path.exists(), "autocomplete must not restore missing worktrees");
            assert_eq!(f.runtime.live(id).process, ui::ProcessState::NotRunning);
        }
        assert!(f.runtime.execute(UiCommand::WorkspaceSearchFiles {
            thread_id: "unknown-thread".into(), query: "".into(),
        }).await.is_err());
    }
    /// Read-only checks announce current upstream releases without installing;
    /// explicit authorization remains component-scoped.
    #[tokio::test]
    async fn upstream_checks_never_install_and_authorization_is_component_scoped() {
        let f = fixture();
        let managed = &f.runtime.omp_setup.managed;
        let selected = managed.selection().unwrap();
        // Updates retain an already prepared private environment.
        let profile = managed.profile_paths("default").unwrap();
        crate::paths::create_private_dir(&profile.config_root).unwrap();
        crate::paths::write_atomic(&managed.directory.join("onboarding-complete.json"), b"{\"profile\":\"default\",\"completed\":true,\"policy_revision\":1}\n", 0o600).unwrap();
        assert_eq!(f.runtime.ensure_automatic_onboarding().await.unwrap()["completion"], true);
        let selection_path = managed.directory.join("active.json");
        let before = std::fs::read(&selection_path).unwrap();
        let releases = &managed.releases;
        crate::bridge_updates::pin_release(releases, "0.10.3", &"b".repeat(40));
        async fn wait_for_check(runtime: &Arc<Runtime>, bridge: bool) {
            tokio::time::timeout(std::time::Duration::from_secs(3), async {
                while if bridge { runtime.setup_state().bridge_update.checking } else { runtime.setup_state().update.checking } {
                    tokio::task::yield_now().await;
                }
            }).await.unwrap();
        }
        let assert_not_installed = || {
            let setup = f.runtime.setup_state();
            assert!(!setup.update.updating && !setup.bridge_update.updating);
            assert!(setup.update.phase.is_none() && setup.bridge_update.phase.is_none());
            assert!(setup.install.is_none());
            assert_eq!(std::fs::read(&selection_path).unwrap(), before);
            assert!(!managed.directory.join("staging").exists());
        };
        // A bridge check already in flight must not block an OMP-only check,
        // and even its stale availability/error/timestamp must remain untouched.
        let bridge_before = f.runtime.setup_state().bridge_update;
        let mut unrelated_bridge = bridge_before.clone();
        unrelated_bridge.checking = true;
        unrelated_bridge.available_version = Some("98.1.0".into());
        unrelated_bridge.checked_ms = Some(123);
        unrelated_bridge.error = Some("Previous bridge check failure".into());
        unrelated_bridge.error_kind = Some(ui::OmpUpdateErrorKind::Check);
        f.runtime.update_setup(|state| state.bridge_update = unrelated_bridge.clone());
        let bridge_guard = f.runtime.omp_setup.bridge_check_gate.lock().await;
        // The upstream fixture is newer than the selected runtime.
        f.runtime.execute(UiCommand::OmpUpdateCheck).await.unwrap();
        wait_for_check(&f.runtime, false).await;
        let omp_checked = f.runtime.setup_state().update;
        assert_eq!(omp_checked.available_version.as_deref(), Some("18.13.3"));
        assert!(omp_checked.checked_ms.is_some() && omp_checked.error.is_none());
        assert_eq!(f.runtime.setup_state().bridge_update, unrelated_bridge);
        assert_not_installed();
        drop(bridge_guard);
        f.runtime.update_setup(|state| state.bridge_update = bridge_before);
        // Reciprocal checks preserve the unrelated component's pending state.
        let mut unrelated_omp = omp_checked.clone();
        unrelated_omp.checking = true;
        unrelated_omp.error = Some("Previous OMP check failure".into());
        unrelated_omp.error_kind = Some(ui::OmpUpdateErrorKind::Check);
        f.runtime.update_setup(|state| state.update = unrelated_omp.clone());
        let omp_guard = f.runtime.omp_setup.omp_check_gate.lock().await;
        f.runtime.execute(UiCommand::BridgeUpdateCheck).await.unwrap();
        wait_for_check(&f.runtime, true).await;
        assert_eq!(f.runtime.setup_state().bridge_update.available_version.as_deref(), Some("0.10.3"));
        assert!(f.runtime.setup_state().bridge_update.error.is_none());
        assert_eq!(f.runtime.setup_state().update, unrelated_omp);
        assert_not_installed();
        drop(omp_guard);
        f.runtime.update_setup(|state| state.update = omp_checked);
        // A selection already matching upstream has nothing to offer.
        managed.pin_release(&selected.binary.version, &selected.binary.sha256);
        crate::bridge_updates::pin_release(releases, &selected.bridge_version, &selected.bridge_commit);
        for (command, bridge) in [(UiCommand::OmpUpdateCheck, false), (UiCommand::BridgeUpdateCheck, true)] {
            f.runtime.execute(command).await.unwrap();
            wait_for_check(&f.runtime, bridge).await;
            let setup = f.runtime.setup_state();
            let update = if bridge { setup.bridge_update } else { setup.update };
            assert_eq!((update.available_version, update.error), (None, None));
        }
        let pinned = releases.pins();
        // Lookup failures remain check failures, without changing installation.
        let checked_bridge = f.runtime.setup_state().bridge_update;
        releases.script("https://github.com/can1357/oh-my-pi/releases/latest", crate::release_http::Reply::status(503, &[]));
        f.runtime.execute(UiCommand::OmpUpdateCheck).await.unwrap();
        wait_for_check(&f.runtime, false).await;
        assert_eq!(f.runtime.setup_state().update.error_kind, Some(ui::OmpUpdateErrorKind::Check));
        assert_eq!(f.runtime.setup_state().bridge_update, checked_bridge);
        let failed_omp = f.runtime.setup_state().update;
        releases.script("https://github.com/MelonSmasher/omp-noli/releases/latest", crate::release_http::Reply::status(503, &[]));
        f.runtime.execute(UiCommand::BridgeUpdateCheck).await.unwrap();
        wait_for_check(&f.runtime, true).await;
        assert_eq!(f.runtime.setup_state().bridge_update.error_kind, Some(ui::OmpUpdateErrorKind::Check));
        assert_eq!(f.runtime.setup_state().update, failed_omp);
        assert_not_installed();
        releases.pin(pinned);
        // A missing active record must never turn a read-authorized check
        // into first-run installation. No download response is configured.
        std::fs::remove_file(&selection_path).unwrap();
        for (command, bridge) in [(UiCommand::OmpUpdateCheck, false), (UiCommand::BridgeUpdateCheck, true)] {
            let unrelated = if bridge { f.runtime.setup_state().update } else { f.runtime.setup_state().bridge_update };
            f.runtime.execute(command).await.unwrap();
            wait_for_check(&f.runtime, bridge).await;
            let setup = f.runtime.setup_state();
            assert_eq!(if bridge { setup.update.clone() } else { setup.bridge_update.clone() }, unrelated);
            assert!(!setup.update.updating && !setup.bridge_update.updating);
            assert!(setup.install.is_none());
            assert!(!selection_path.exists());
            assert!(!managed.directory.join("staging").exists());
        }
        crate::paths::write_atomic(&selection_path, &before, 0o600).unwrap();
        assert_not_installed();
        // Current runtime authorization neither downloads nor touches the bridge.
        std::fs::write(managed.binary_path(&selected.binary).parent().unwrap().join("sdk-ready.json"), b"{}").unwrap();
        let check_guard = f.runtime.omp_setup.omp_check_gate.lock().await;
        tokio::time::timeout(Duration::from_millis(100), f.runtime.execute(UiCommand::OmpUpdate)).await.expect("acceptance does not wait for a check").unwrap();
        drop(check_guard);
        assert!(f.runtime.setup_state().update.updating);
        assert!(!f.runtime.setup_state().bridge_update.updating);
        tokio::time::timeout(std::time::Duration::from_secs(3), async {
            while f.runtime.setup_state().update.updating { tokio::task::yield_now().await; }
        }).await.unwrap();
        let update = f.runtime.setup_state().update;
        assert!(update.error.is_none(), "runtime update failed: {:?}", update.error);
        assert_eq!(update.available_version, None);
        assert_eq!(std::fs::read(&selection_path).unwrap(), before);
        // A current plugin's explicit update leaves the runtime unchanged.
        f.runtime.execute(UiCommand::BridgeUpdate).await.unwrap();
        assert!(!f.runtime.setup_state().update.updating);
        assert!(f.runtime.setup_state().bridge_update.updating);
        tokio::time::timeout(std::time::Duration::from_secs(3), async {
            while f.runtime.setup_state().bridge_update.updating { tokio::task::yield_now().await; }
        }).await.unwrap();
        let bridge_update = f.runtime.setup_state().bridge_update;
        assert!(bridge_update.error.is_none(), "bridge update failed: {:?}", bridge_update.error);
        assert_eq!(std::fs::read(&selection_path).unwrap(), before);
        // An authorized download failure is not a check failure and
        // cannot erase unrelated component state or replace the active pair.
        let untouched_omp = f.runtime.setup_state().update;
        crate::bridge_updates::pin_release(releases, "0.10.3", &"b".repeat(40));
        f.runtime.execute(UiCommand::BridgeUpdate).await.unwrap();
        tokio::time::timeout(std::time::Duration::from_secs(3), async {
            while f.runtime.setup_state().bridge_update.updating { tokio::task::yield_now().await; }
        }).await.unwrap();
        let bridge_failure = f.runtime.setup_state().bridge_update;
        assert!(bridge_failure.error.as_deref().unwrap().contains("requests are offline"));
        assert_eq!(bridge_failure.error_kind, Some(ui::OmpUpdateErrorKind::Update));
        assert_eq!(f.runtime.setup_state().update, untouched_omp);
        assert_eq!(std::fs::read(&selection_path).unwrap(), before);
        f.runtime.execute(UiCommand::BridgeUpdateCheck).await.unwrap();
        wait_for_check(&f.runtime, true).await;
        assert_eq!(f.runtime.setup_state().bridge_update.error, bridge_failure.error);
        assert_eq!(f.runtime.setup_state().bridge_update.error_kind, Some(ui::OmpUpdateErrorKind::Update));
        assert_eq!(f.runtime.setup_state().bridge_update.available_version.as_deref(), Some("0.10.3"));
        assert_eq!(f.runtime.setup_state().update, untouched_omp);
        assert_not_installed();
        // Updating OMP does not authorize a pending bridge update.
        let before_bridge = f.runtime.setup_state().bridge_update;
        f.runtime.execute(UiCommand::OmpUpdate).await.unwrap();
        assert!(f.runtime.setup_state().update.updating && !f.runtime.setup_state().bridge_update.updating);
        tokio::time::timeout(Duration::from_secs(3), async {
            while f.runtime.setup_state().update.updating { tokio::task::yield_now().await; }
        }).await.unwrap();
        assert!(f.runtime.setup_state().update.error.is_none());
        assert_eq!(f.runtime.setup_state().bridge_update, before_bridge);
        assert_eq!(std::fs::read(&selection_path).unwrap(), before);
    }

    #[tokio::test]
    async fn upstream_startup_offers_missing_components_without_installing() {
        let f = fixture();
        let managed = &f.runtime.omp_setup.managed;
        let active = managed.directory.join("active.json");
        std::fs::remove_file(&active).unwrap();
        f.runtime.start_omp_updates();
        tokio::time::timeout(Duration::from_secs(3), async {
            loop {
                let state = f.runtime.setup_state();
                if state.update.checked_ms.is_some() && state.bridge_update.checked_ms.is_some() { break; }
                tokio::task::yield_now().await;
            }
        }).await.unwrap();
        let state = f.runtime.setup_state();
        assert_eq!(state.update.available_version.as_deref(), Some("18.13.3"));
        assert_eq!(
            state.bridge_update.available_version.as_deref(),
            Some("0.1.0")
        );
        assert!(!active.exists() && !managed.directory.join("staging").exists());
        assert!(state.install.is_none() && !state.update.updating && !state.bridge_update.updating);
        assert!(managed.releases.requested().iter().all(|url| url.ends_with("/releases/latest")));
        f.runtime.omp_setup.shutdown.cancel();
    }

    #[derive(Debug, Default)]
    struct NoLaunch(std::sync::atomic::AtomicUsize);

    #[async_trait::async_trait]
    impl noli_adapter_omp::Launcher for NoLaunch {
        async fn launch(&self, _: noli_adapter_omp::LaunchCommand) -> std::result::Result<tokio::process::Child, noli_protocol::AgentError> {
            self.0.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            Err(noli_protocol::AgentError::Input { message: "No process should run before the pinned pair is verified".into() })
        }
    }

    /// Publication owns the activation exclusion until its journal transaction
    /// ends: cancelling the waiter (shutdown) never lets a launch take an
    /// activation lease while the selection is being published.
    #[tokio::test]
    async fn cancelled_activation_waiter_keeps_exclusion_until_publication_ends() {
        let f = fixture();
        let managed = f.runtime.omp_setup.managed.clone();
        let active = managed.selection().unwrap();
        let mut next = active.clone();
        next.id = "generation-next".into();
        next.state_generation = next.id.clone();
        next.previous = Some(active.id.clone());
        let new_root = managed.state_root(&next);
        crate::paths::create_private_dir(&new_root).unwrap();
        let gate = crate::managed_omp::WriteGate::hold(&managed.directory);
        let exclusion = managed.activation.clone().write_owned().await;
        let waiter = tokio::spawn({
            let (runtime, selection, old_root) = (f.runtime.clone(), next.clone(), managed.state_root(&active));
            async move { runtime.publish_activation(exclusion, selection, Some(old_root), new_root).await }
        });
        gate.entered().await;
        waiter.abort();
        assert!(waiter.await.unwrap_err().is_cancelled());
        // A launch takes an activation read lease.
        assert!(tokio::time::timeout(Duration::from_millis(300), managed.activation.read()).await.is_err(),
            "a launch was admitted while a cancelled waiter's publication was still running");
        gate.release();
        drop(tokio::time::timeout(Duration::from_secs(5), managed.activation.read()).await.expect("exclusion ends with publication"));
        assert_eq!(managed.selection().unwrap().id, "generation-next");
        assert_eq!(std::fs::read(managed.directory.join("activation.json")).unwrap(), b"null", "the journal transaction completed");
    }

    /// An update first completes an interrupted activation journal (binding
    /// remap, then the fsynced journal clear) on the blocking pool: with that
    /// work stalled, the async worker keeps running (PERFORMANCE.md section 4).
    #[tokio::test]
    async fn pre_update_journal_recovery_stays_off_the_async_worker() {
        use std::sync::atomic::{AtomicUsize, Ordering};
        let f = fixture();
        let managed = f.runtime.omp_setup.managed.clone();
        let active = managed.selection().unwrap();
        let (old_root, new_root) = (f.dir.path().join("generations/interrupted-old"), managed.state_root(&active));
        let thread = ThreadId::new("interrupted-activation");
        f.runtime.core().decide(&thread, &[
            DecidedEvent::ThreadCreated { project_id: None, title: "Interrupted".into(), workspace: ui::Workspace { kind: ui::WorkspaceKind::Temporary, path: f.dir.path().to_string_lossy().into(), branch: None, base: None }, settings: settings() },
            DecidedEvent::BindingActivated { binding_id: noli_core::BindingId::new("interrupted"), session: noli_protocol::NativeSessionId::new("interrupted"),
                handle: noli_protocol::ResumeHandle(serde_json::json!({"sessionId":"interrupted","sessionFile":old_root.join("agent/sessions/a.jsonl")})), parent: None, branched_from: None },
        ]).unwrap();
        // Published but not yet remapped: the active record names the journal's selection.
        let journal = serde_json::json!({"selection": active, "old_root": old_root, "new_root": new_root, "published": true});
        crate::paths::write_atomic(&managed.directory.join("activation.json"), &serde_json::to_vec(&journal).unwrap(), 0o600).unwrap();
        let gate = crate::managed_omp::WriteGate::hold(&managed.directory);
        let ticks = Arc::new(AtomicUsize::new(0));
        let holder = std::thread::spawn({
            let (gate, ticks) = (gate.shared(), ticks.clone());
            move || {
                let deadline = std::time::Instant::now() + Duration::from_secs(10);
                while !gate.reached() { assert!(std::time::Instant::now() < deadline, "recovery never reached its gate"); std::thread::sleep(Duration::from_millis(1)); }
                let before = ticks.load(Ordering::SeqCst);
                std::thread::sleep(Duration::from_millis(300));
                let during = ticks.load(Ordering::SeqCst) - before;
                gate.release();
                during
            }
        });
        let ticker = async { loop { tokio::time::sleep(Duration::from_millis(10)).await; ticks.fetch_add(1, Ordering::SeqCst); } };
        // Only recovery matters here; the rest of the (offline) update may fail.
        let _ = tokio::select! { result = f.runtime.prepare_managed_pair(false, false) => result, () = ticker => unreachable!() };
        let during = holder.join().unwrap();
        assert!(during >= 10, "stalled journal recovery stopped the async worker ({during} ticks in 300 ms)");
        let bindings = f.runtime.core().profile_native_bindings("default").unwrap();
        let (_, _, _, handle) = bindings.iter().find(|(binding, ..)| binding == "interrupted").expect("binding kept");
        assert_eq!(handle["sessionFile"], serde_json::json!(new_root.join("agent/sessions/a.jsonl")), "the binding was remapped to the published generation");
        assert_eq!(std::fs::read(managed.directory.join("activation.json")).unwrap(), b"null", "the journal was cleared");
    }

    /// An explicit fresh install freezes the upstream tag identity and rejects
    /// moved tags or corrupted binaries before activation or code execution.
    #[tokio::test]
    async fn fresh_install_resolves_upstream_and_fails_closed() {
        use crate::release_http::Reply;
        let launcher = Arc::new(NoLaunch::default());
        let f = fixture_with_launcher(launcher.clone());
        let managed = &f.runtime.omp_setup.managed;
        let selected = managed.selection().unwrap();
        let active = managed.directory.join("active.json");
        std::fs::remove_file(&active).unwrap();
        /// Starts a fresh install once the previous attempt released its gate
        /// (a started attempt clears the last error), and returns its error.
        async fn install(runtime: &Arc<Runtime>) -> String {
            loop {
                runtime.install_omp().await.unwrap();
                if runtime.setup_state().install.is_some_and(|install| install.error.is_none()) { break; }
                tokio::task::yield_now().await;
            }
            tokio::time::timeout(Duration::from_secs(3), async {
                loop {
                    if let Some(error) = runtime.setup_state().install.and_then(|install| install.error) { return error; }
                    tokio::task::yield_now().await;
                }
            }).await.unwrap()
        }
        // Resolve the original tag, then observe it move before preparation.
        let tag = format!("v{}", selected.bridge_version);
        crate::bridge_updates::pin_release(&managed.releases, &selected.bridge_version, &selected.bridge_commit);
        crate::bridge_updates::advertise_tag(&managed.releases, &tag, &"c".repeat(40));
        let refs = "https://github.com/MelonSmasher/omp-noli.git/info/refs?service=git-upload-pack";
        let line = format!("{} refs/tags/{tag}\n", selected.bridge_commit);
        managed.releases.push(refs, Reply::ok(format!("{:04x}{line}0000", line.len() + 4)));
        let _error = install(&f.runtime).await;
        assert!(!active.exists());
        assert_eq!(launcher.0.load(std::sync::atomic::Ordering::Relaxed), 0);
        assert!(!managed.releases.requested().iter().any(|url| url.contains("/tar.gz/")), "moved tag must stop before archive download");
        // The stable tag resolves, but the executable download has other bytes.
        crate::bridge_updates::advertise_tag(&managed.releases, &tag, &selected.bridge_commit);
        let pinned = b"pinned official executable";
        managed.pin_release("18.13.3", &format!("{:x}", <sha2::Sha256 as sha2::Digest>::digest(pinned)));
        let download = format!("https://github.com/can1357/oh-my-pi/releases/download/v18.13.3/{}", selected.binary.asset);
        managed.releases.script(&download, Reply::ok(b"tampered official executable".to_vec()));
        let error = install(&f.runtime).await;
        assert_eq!(error, "Official executable checksum or size mismatch; previous runtime retained");
        assert_eq!(managed.releases.requests(&download), 1);
        assert!(!managed.binary_path(&managed.fixture_binary().unwrap()).exists(), "mismatched bytes are never published");
        assert!(!active.exists(), "nothing was activated");
        assert_eq!(launcher.0.load(std::sync::atomic::Ordering::Relaxed), 0);
    }

    /// #242: a fresh install refused by an exhausted anonymous quota (scripted
    /// 403, `x-ratelimit-remaining: 0`) shows the reset time and retries by
    /// itself after the reset, never before it.
    #[tokio::test]
    async fn rate_limited_fresh_install_reports_reset_and_retries_after_it() {
        use crate::release_http::Reply;
        let f = fixture();
        let managed = &f.runtime.omp_setup.managed;
        std::fs::remove_file(managed.directory.join("active.json")).unwrap();
        // The pinned bridge tag's ref advertisement is the first request.
        let refs = "https://github.com/MelonSmasher/omp-noli.git/info/refs?service=git-upload-pack";
        let reset = crate::reactor::now_ms() / 1000 + 120;
        managed.releases.script(refs, Reply::status(403, &[("x-ratelimit-remaining", "0"), ("x-ratelimit-reset", &reset.to_string())]));
        let settled = |runtime: &Arc<Runtime>| runtime.setup_state().install.as_ref().is_some_and(|install| install.error.is_some());
        let install_error = |runtime: &Arc<Runtime>| runtime.setup_state().install.and_then(|install| install.error).unwrap_or_default();
        f.runtime.install_omp().await.unwrap();
        tokio::time::timeout(Duration::from_secs(3), async { while !settled(&f.runtime) { tokio::task::yield_now().await; } }).await.unwrap();
        let error = install_error(&f.runtime);
        assert!(error.starts_with(&format!("GitHub release refused (HTTP 403); rate-limited until {}. Noli retries automatically at ", crate::release_http::utc(reset * 1000))), "{error}");
        assert_eq!(f.runtime.setup_state().bridge_update.error.as_deref(), Some(error.as_str()));
        assert_eq!(managed.releases.requests(refs), 1);
        // The quota recovers; the next answer is an ordinary refusal so the
        // retry is observable and schedules nothing further.
        managed.releases.script(refs, Reply::status(404, &[]));
        tokio::time::pause();
        let settle = || async { for _ in 0..10_000 { tokio::task::yield_now().await; } };
        tokio::time::advance(Duration::from_secs(100)).await;
        settle().await;
        assert_eq!(install_error(&f.runtime), error, "no retry before the reset");
        assert_eq!(managed.releases.requests(refs), 1, "no request before the reset");
        tokio::time::advance(Duration::from_secs(30)).await;
        let mut retried = String::new();
        for _ in 0..100_000 {
            retried = install_error(&f.runtime);
            if retried != error && settled(&f.runtime) { break; }
            tokio::task::yield_now().await;
        }
        assert_eq!(retried, "GitHub release refused (HTTP 404)");
        assert_eq!(managed.releases.requests(refs), 2, "exactly one automatic retry");
        assert!(!managed.directory.join("active.json").exists());
        tokio::time::advance(Duration::from_secs(24 * 60 * 60)).await;
        settle().await;
        assert_eq!(install_error(&f.runtime), retried, "ordinary failures are not retried automatically");
        assert_eq!(managed.releases.requests(refs), 2, "ordinary failures send no further requests");
    }

    /// #242: npm rate-limiting the SDK archive during a fresh install keeps
    /// its status and reset through SDK preparation, so setup retries itself.
    #[tokio::test]
    async fn rate_limited_sdk_archive_retries_installation_after_the_reset() {
        use crate::release_http::Reply;
        let f = fixture();
        let managed = &f.runtime.omp_setup.managed;
        let selected = managed.selection().unwrap();
        std::fs::remove_file(managed.directory.join("active.json")).unwrap();
        crate::bridge_updates::pin_release(&managed.releases, &selected.bridge_version, &selected.bridge_commit);
        // The cached executable matches; only its SDK still needs preparing.
        managed.pin_release(&selected.binary.version, &selected.binary.sha256);
        let version = &selected.binary.version;
        let tarball = format!("https://registry.npmjs.org/@oh-my-pi/pi-coding-agent/-/pi-coding-agent-{version}.tgz");
        let integrity = managed.pin_sdk(b"archive");
        managed.releases.script(&format!("https://registry.npmjs.org/@oh-my-pi/pi-coding-agent/{version}"), Reply::ok(serde_json::json!({
            "name": "@oh-my-pi/pi-coding-agent", "version": version, "dist": {"tarball": tarball, "integrity": integrity},
        }).to_string()));
        managed.releases.script(&tarball, Reply::status(429, &[("retry-after", "120")]));
        let install_error = |runtime: &Arc<Runtime>| runtime.setup_state().install.and_then(|install| install.error).unwrap_or_default();
        f.runtime.install_omp().await.unwrap();
        tokio::time::timeout(Duration::from_secs(3), async { while install_error(&f.runtime).is_empty() { tokio::task::yield_now().await; } }).await.unwrap();
        let error = install_error(&f.runtime);
        assert!(error.starts_with("Official SDK archive refused (HTTP 429); rate-limited until ") && error.contains(". Noli retries automatically at "), "{error}");
        assert_eq!(managed.releases.requests(&tarball), 1);
        tokio::time::pause();
        tokio::time::advance(Duration::from_secs(100)).await;
        for _ in 0..10_000 { tokio::task::yield_now().await; }
        assert_eq!(managed.releases.requests(&tarball), 1, "no request before the reset");
        tokio::time::advance(Duration::from_secs(30)).await;
        for _ in 0..100_000 {
            if managed.releases.requests(&tarball) == 2 { break; }
            tokio::task::yield_now().await;
        }
        assert_eq!(managed.releases.requests(&tarball), 2, "the installation retried after the reset");
        assert!(!managed.directory.join("active.json").exists());
    }

    #[tokio::test]
    async fn task_dismiss_command_updates_summary_journal_and_rejects_wrong_conversations() {
        let f = fixture();
        let create = || UiCommand::ThreadsCreate {
            project_id: None, title: None, worktree: false, base: None, settings: settings(),
        };
        let R::ThreadsCreate(thread) = f.runtime.execute(create()).await.unwrap() else { panic!("thread"); };
        let R::ThreadsCreate(other) = f.runtime.execute(create()).await.unwrap() else { panic!("thread"); };
        let binding = noli_core::BindingId::generate();
        let foreign = noli_core::BindingId::generate();
        for (id, binding) in [(&thread.id, &binding), (&other.id, &foreign)] {
            f.runtime.core().decide(&ThreadId::new(id), &[DecidedEvent::BindingActivated {
                binding_id: binding.clone(), session: noli_protocol::NativeSessionId::new(binding.as_str()),
                handle: noli_protocol::ResumeHandle(serde_json::json!({})), parent: None, branched_from: None,
            }]).unwrap();
        }
        let tasks = vec![ui::TaskListItem { phase: "done".into(), text: "Ship".into() }];
        let dismiss = |binding: &noli_core::BindingId, tasks: Vec<ui::TaskListItem>| UiCommand::ThreadsDismissTasks {
            thread_id: thread.id.clone(), binding_id: binding.to_string(), tasks,
        };
        let head = f.runtime.core().head().unwrap();
        let R::ThreadsDismissTasks(summary) = f.runtime.execute(dismiss(&binding, tasks.clone())).await.unwrap() else { panic!("dismiss"); };
        assert_eq!(summary.presentation.dismissed_task_lists, vec![ui::TaskListDismissal {
            binding_id: binding.to_string(), tasks: tasks.clone(),
        }]);
        assert_eq!(f.runtime.thread_snapshot(&thread.id).unwrap().thread.presentation, summary.presentation);
        let id = ThreadId::new(&thread.id);
        assert!(f.runtime.core().journal_after(head, JournalFilter::Thread(&id), 100).unwrap().iter()
            .any(|entry| matches!(entry, JournalEntry::Thread { .. })));
        let head = f.runtime.core().head().unwrap();
        let R::ThreadsDismissTasks(repeated) = f.runtime.execute(dismiss(&binding, tasks.clone())).await.unwrap() else { panic!("dismiss"); };
        assert_eq!(repeated.presentation, summary.presentation);
        assert_eq!(f.runtime.core().head().unwrap(), head);
        assert!(f.runtime.execute(dismiss(&foreign, tasks.clone())).await.is_err());
        assert!(f.runtime.execute(dismiss(&binding, vec![])).await.is_err());
        let replacement = noli_core::BindingId::generate();
        f.runtime.core().decide(&id, &[DecidedEvent::BindingActivated {
            binding_id: replacement.clone(), session: noli_protocol::NativeSessionId::new("replacement"),
            handle: noli_protocol::ResumeHandle(serde_json::json!({})), parent: None, branched_from: None,
        }]).unwrap();
        assert!(f.runtime.execute(dismiss(&binding, tasks.clone())).await.is_err());
        let R::ThreadsDismissTasks(replaced) = f.runtime.execute(dismiss(&replacement, tasks)).await.unwrap() else { panic!("dismiss"); };
        assert_eq!(replaced.presentation.dismissed_task_lists.len(), 2);
        assert!(f.runtime.summary(&other.id).unwrap().presentation.dismissed_task_lists.is_empty());
        let reopened = Core::open(&f.dir.path().join("noli.db")).unwrap();
        assert_eq!(reopened.thread(&id).unwrap().presentation, replaced.presentation);
    }

    #[tokio::test]
    async fn projectless_threads_are_private_isolated_persisted_and_retained() {
        let f = fixture();
        let create = || UiCommand::ThreadsCreate {
            project_id: None, title: None, worktree: false, base: None, settings: settings(),
        };
        let R::ThreadsCreate(first) = f.runtime.execute(create()).await.unwrap() else { panic!("thread"); };
        let R::ThreadsCreate(second) = f.runtime.execute(create()).await.unwrap() else { panic!("thread"); };
        assert!(first.project_id.is_none());
        assert_eq!(first.workspace.kind, ui::WorkspaceKind::Temporary);
        assert_eq!(first.workspace.branch, None);
        assert_eq!(first.workspace.base, None);
        assert_ne!(first.workspace.path, second.workspace.path);
        assert!(f.runtime.core().list_projects().unwrap().is_empty());
        let root = std::fs::canonicalize(std::env::temp_dir()).unwrap();
        for thread in [&first, &second] {
            let path = std::path::Path::new(&thread.workspace.path);
            assert_eq!(path.parent(), Some(root.as_path()));
            assert!(!path.join(".git").exists());
            #[cfg(unix)]
            {
                use std::os::unix::fs::MetadataExt;
                let metadata = std::fs::metadata(path).unwrap();
                assert_eq!(metadata.mode() & 0o777, 0o700);
                assert_eq!(metadata.uid(), nix::unistd::geteuid().as_raw());
            }
        }
        let file = std::path::Path::new(&first.workspace.path).join("keep.txt");
        std::fs::write(&file, "user work").unwrap();
        assert!(!std::path::Path::new(&second.workspace.path).join("keep.txt").exists());
        let reopened = Core::open(&f.dir.path().join("noli.db")).unwrap();
        assert_eq!(reopened.thread(&ThreadId::new(&first.id)).unwrap().workspace, first.workspace);
        assert_eq!(reopened.thread(&ThreadId::new(&first.id)).unwrap().project_id, None);
        assert!(reopened.list_projects().unwrap().is_empty());
        assert!(f.runtime.workspace_state(&first.id).await.unwrap().changes.is_empty());
        assert_eq!(f.runtime.workspace_diff(&first.id, "keep.txt").await.unwrap_err().to_ui("test").code, "not_git");
        assert_eq!(sources::link_change(&f.runtime, &first.id, "1").await.unwrap_err().to_ui("test").code, "not_git");
        f.runtime.reactor.refresh_thread(&f.runtime, &first.id, true).await.unwrap();
        f.runtime.apply_preferences(ui::PreferencesApply {
            expected: f.runtime.get_preferences().await.unwrap().revision,
            scope: ui::PreferenceScope::ThisMachine,
            edits: vec![
                ui::PreferenceEdit { key: ui::PreferenceKey::WorktreeOnDelete, change: ui::PreferenceChange::Set(ui::PreferenceValue::WorktreeOnDelete(true)) },
                ui::PreferenceEdit { key: ui::PreferenceKey::WorktreeAfterDays, change: ui::PreferenceChange::Set(ui::PreferenceValue::WorktreeAfterDays(Some(1))) },
            ],
        }).await.unwrap();
        for command in [
            UiCommand::ThreadsSettle { thread_id: first.id.clone() },
            UiCommand::ThreadsArchive { thread_id: first.id.clone() },
            UiCommand::ThreadsDelete { thread_id: first.id.clone() },
        ] {
            f.runtime.execute(command).await.unwrap();
            assert_eq!(std::fs::read_to_string(&file).unwrap(), "user work");
        }
        f.runtime.cleanup_worktrees(crate::reactor::now_ms()).await.unwrap();
        assert!(file.exists());
        std::fs::remove_file(file).unwrap();
        std::fs::remove_dir(&first.workspace.path).unwrap();
        std::fs::remove_dir(&second.workspace.path).unwrap();
    }

    #[tokio::test]
    async fn projectless_restore_refuses_unsafe_paths_and_replacements() {
        let f = fixture();
        let thread = f.runtime.create_thread(None, None, false, None, settings()).await.unwrap();
        let path = std::path::Path::new(&thread.workspace.path);
        std::fs::remove_dir(path).unwrap();
        f.runtime.restore_workspace(&thread).await.unwrap();
        assert!(path.is_dir());
        let mut unsafe_thread = thread.clone();
        unsafe_thread.workspace.path = f.dir.path().join("arbitrary").display().to_string();
        assert_eq!(f.runtime.restore_workspace(&unsafe_thread).await.unwrap_err().to_ui("test").code, "temporary_workspace_blocked");
        assert!(!std::path::Path::new(&unsafe_thread.workspace.path).exists());
        unsafe_thread.workspace.path = format!("{}/", thread.workspace.path);
        assert!(f.runtime.restore_workspace(&unsafe_thread).await.is_err());
        unsafe_thread.workspace.path = format!("{}/./{}", path.parent().unwrap().display(), path.file_name().unwrap().to_str().unwrap());
        assert!(f.runtime.restore_workspace(&unsafe_thread).await.is_err());
        unsafe_thread.workspace.path = path.parent().unwrap().join("noli-thread-other-0123456789abcdef").display().to_string();
        assert!(f.runtime.restore_workspace(&unsafe_thread).await.is_err());
        std::fs::remove_dir(path).unwrap();
        std::fs::write(path, "replacement").unwrap();
        assert_eq!(f.runtime.restore_workspace(&thread).await.unwrap_err().to_ui("test").code, "temporary_workspace_blocked");
        assert_eq!(std::fs::read_to_string(path).unwrap(), "replacement");
        std::fs::remove_file(path).unwrap();
        assert!(f.runtime.workspace_state(&thread.id).await.unwrap().changes.is_empty());
        #[cfg(unix)]
        {
            let target = f.dir.path().join("symlink-target");
            std::fs::create_dir(&target).unwrap();
            std::os::unix::fs::symlink(&target, path).unwrap();
            assert!(f.runtime.restore_workspace(&thread).await.is_err());
            std::fs::remove_file(path).unwrap();
            std::os::unix::fs::symlink(f.dir.path().join("missing-target"), path).unwrap();
            assert!(f.runtime.restore_workspace(&thread).await.is_err());
            std::fs::remove_file(path).unwrap();
            f.runtime.restore_workspace(&thread).await.unwrap();
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o755)).unwrap();
            assert!(f.runtime.restore_workspace(&thread).await.is_err());
            std::fs::remove_dir(path).unwrap();
        }
    }

    #[tokio::test]
    async fn projectless_git_options_and_project_default_are_rejected() {
        let f = fixture();
        for (worktree, base) in [(true, None), (false, Some("refs/heads/main".into()))] {
            let error = f.runtime.execute(UiCommand::ThreadsCreate {
                project_id: None, title: None, worktree, base, settings: settings(),
            }).await.unwrap_err();
            assert_eq!(error.to_ui("test").code, "not_git");
        }
        let before = f.runtime.settings().await.unwrap();
        let error = f.runtime.apply_preferences(ui::PreferencesApply {
            expected: f.runtime.get_preferences().await.unwrap().revision,
            scope: ui::PreferenceScope::ThisMachine,
            edits: vec![ui::PreferenceEdit { key: ui::PreferenceKey::DefaultWorkspace, change: ui::PreferenceChange::Set(ui::PreferenceValue::DefaultWorkspace(ui::WorkspaceKind::Temporary)) }],
        }).await.unwrap_err();
        assert_eq!(error.to_ui("test").code, "preferences.invalid");
        assert_eq!(f.runtime.settings().await.unwrap(), before);
        assert!(f.runtime.core().list_threads().unwrap().is_empty());
        assert!(f.runtime.core().list_projects().unwrap().is_empty());
    }

    #[tokio::test]
    async fn project_icon_dispatch_reads_registered_root_without_mutation() {
        let f = fixture();
        let folder = f.dir.path().join("icon-project");
        std::fs::create_dir(&folder).expect("folder");
        let added = crate::sources::add_project(
            &f.runtime,
            ui::ProjectSource::LocalFolder { path: folder.to_string_lossy().into_owned(), create: false },
            settings(),
        ).await.expect("project");
        let command = UiCommand::ProjectsIcon { project_id: added.project.id.clone() };
        assert_eq!(f.runtime.execute(command.clone()).await.expect("missing icon"), R::ProjectsIcon(None));
        std::fs::write(folder.join("logo.svg"), b"<svg xmlns=\"http://www.w3.org/2000/svg\"/>").expect("icon");
        let result = f.runtime.execute(command).await.expect("icon read");
        let R::ProjectsIcon(Some(icon)) = result else { panic!("icon result"); };
        assert_eq!(icon.path, "logo.svg");
        assert!(icon.data_url.starts_with("data:image/png;base64,"));
        assert_eq!(icon.variants.len(), 8);
        assert_eq!(f.runtime.project(&added.project.id).expect("project"), added.project);
        assert!(f.runtime.execute(UiCommand::ProjectsIcon { project_id: "unknown".into() }).await.is_err());
    }

    /// Stop is the background half of a put-away; it ends with the process exited.
    async fn wait_exited(runtime: &Arc<Runtime>, thread: &str) {
        if tokio::time::timeout(Duration::from_secs(5), async {
            while runtime.live(thread).process != ui::ProcessState::Exited {
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
        })
        .await
        .is_err()
        {
            panic!("the background Stop exits the process; still {:?}", runtime.live(thread).process);
        }
    }

    /// Retry and cancel of a failed clone reply once their decision is
    /// recorded; the partial checkout is removed in the background, and its
    /// folder stays reserved meanwhile.
    #[tokio::test]
    async fn clone_retry_and_cancel_remove_partial_checkouts_in_the_background() {
        let f = fixture();
        let root = std::fs::canonicalize(f.dir.path()).expect("dir");
        let destination = root.join("partial");
        let added = crate::sources::add_project(&f.runtime, ui::ProjectSource::GitUrl {
            // Refused at once: nothing listens on port 1.
            url: "https://127.0.0.1:1/missing.git".into(),
            destination: destination.to_string_lossy().into_owned(),
        }, settings()).await.expect("clone started");
        let id = added.project.id;
        let failed = || async {
            tokio::time::timeout(Duration::from_secs(20), async {
                while !matches!(f.runtime.project(&id).expect("project").clone, Some(ui::CloneProgress::Failed { .. })) {
                    tokio::time::sleep(Duration::from_millis(20)).await;
                }
            }).await.expect("clone failed");
        };
        failed().await;
        let partial = || std::fs::create_dir_all(destination.join(".git")).expect("partial clone");
        partial();
        let retried = crate::sources::retry_clone(&f.runtime, &id).await.expect("retry");
        assert!(matches!(retried.clone, Some(ui::CloneProgress::Running { .. })), "{:?}", retried.clone);
        failed().await;
        assert!(!destination.exists(), "the retry removed the partial checkout before cloning");
        partial();
        crate::sources::cancel_clone(&f.runtime, &id).await.expect("cancel");
        assert!(f.runtime.project(&id).is_err(), "the project is removed at once");
        tokio::time::timeout(Duration::from_secs(20), async {
            while destination.exists() { tokio::time::sleep(Duration::from_millis(20)).await; }
        }).await.expect("the partial checkout is removed in the background");
    }

    /// Delete acknowledges after the tombstone and cleans up in the
    /// background. If the server stops before that cleanup, the storage
    /// sweep still removes the deleted thread's worktree.
    #[tokio::test]
    async fn tombstoned_worktree_left_by_a_stop_is_removed_by_the_storage_sweep() {
        let f = fixture();
        let repo = std::fs::canonicalize(f.dir.path()).expect("dir").join("swept");
        std::fs::create_dir(&repo).expect("repo");
        for args in [&["init", "-q", "-b", "main"][..], &["-c", "user.name=Noli", "-c", "user.email=noli@example.invalid", "commit", "-q", "--allow-empty", "-m", "init"]] {
            assert!(std::process::Command::new("git").arg("-C").arg(&repo).args(args).status().expect("git").success());
        }
        let added = crate::sources::add_project(
            &f.runtime,
            ui::ProjectSource::LocalFolder { path: repo.to_string_lossy().into_owned(), create: false },
            settings(),
        ).await.expect("project");
        let thread = Box::pin(f.runtime.create_thread(Some(&added.project.id), None, true, None, settings())).await.expect("worktree thread");
        let worktree = std::path::Path::new(&thread.workspace.path);
        assert!(worktree.is_dir());
        // Only the tombstone, as if the server stopped right after the reply.
        f.runtime.core().decide(&ThreadId::new(&thread.id), &[DecidedEvent::ThreadDeleted]).expect("tombstone");
        Box::pin(f.runtime.cleanup_worktrees(crate::reactor::now_ms())).await.expect("sweep");
        assert!(!worktree.exists(), "the sweep removes a tombstoned worktree");
    }

    /// `terminal.open` recreates a removed worktree without the terminal
    /// gate; if cleanup removes it again before the final check, it releases
    /// the gate and restores again rather than running Git under it.
    #[tokio::test]
    async fn terminal_open_restores_worktrees_outside_the_terminal_gate() {
        let f = fixture();
        let repo = std::fs::canonicalize(f.dir.path()).expect("dir").join("restored");
        std::fs::create_dir(&repo).expect("repo");
        let git = |args: &[&str]| assert!(std::process::Command::new("git").arg("-C").arg(&repo).args(args).status().expect("git").success());
        git(&["init", "-q", "-b", "main"]);
        git(&["-c", "user.name=Noli", "-c", "user.email=noli@example.invalid", "commit", "-q", "--allow-empty", "-m", "init"]);
        let added = crate::sources::add_project(
            &f.runtime,
            ui::ProjectSource::LocalFolder { path: repo.to_string_lossy().into_owned(), create: false },
            settings(),
        ).await.expect("project");
        let thread = Box::pin(f.runtime.create_thread(Some(&added.project.id), None, true, None, settings())).await.expect("worktree thread");
        let worktree = std::path::PathBuf::from(&thread.workspace.path);
        let remove = || git(&["worktree", "remove", "--force", worktree.to_str().expect("utf8")]);
        remove();
        let gate = f.runtime.terminal_gate.lock().await;
        let opening = tokio::spawn({
            let runtime = f.runtime.clone();
            let thread = thread.id.clone();
            async move { runtime.execute(UiCommand::TerminalOpen { thread_id: thread, cols: 80, rows: 24, shell_integration: true }).await }
        });
        // Wait for population to finish, not Git's intermediate directory.
        // The completed restoration must still precede the held terminal gate.
        let supervisor = f.runtime.supervisor(&thread.id);
        tokio::time::timeout(Duration::from_secs(20), async {
            while !(f.runtime.worktree_ready(&thread).expect("readiness") && supervisor.action.try_lock().is_ok()) { tokio::time::sleep(Duration::from_millis(10)).await; }
        }).await.expect("the worktree is recreated without the terminal gate");
        // Cleanup removes it again between restoration and the final check.
        remove();
        drop(gate);
        let R::TerminalOpen(opened) = tokio::time::timeout(Duration::from_secs(20), opening).await.expect("opened").expect("task").expect("open")
            else { panic!("terminal result") };
        assert!(worktree.is_dir(), "the removal between checks was restored again");
        f.runtime.terminals.close(&opened.terminal_id).expect("close");
        f.runtime.shutdown().await;
    }

    /// Shell-integration files are written before `terminal_gate` is taken:
    /// only spawning the shell runs under it.
    #[tokio::test]
    async fn terminal_open_prepares_shell_integration_outside_the_terminal_gate() {
        let f = fixture();
        let thread = Box::pin(f.runtime.create_thread(None, None, false, None, settings())).await.expect("temporary thread");
        let root = f.runtime.terminals.integration_root().to_owned();
        let gate = f.runtime.terminal_gate.lock().await;
        let opening = tokio::spawn({
            let runtime = f.runtime.clone();
            let thread = thread.id.clone();
            async move { runtime.execute(UiCommand::TerminalOpen { thread_id: thread, cols: 80, rows: 24, shell_integration: true }).await }
        });
        let integrated = noli_host::login_shell().and_then(|shell| std::path::Path::new(&shell).file_name()?.to_str().map(str::to_owned))
            .is_some_and(|name| matches!(name.as_str(), "zsh" | "bash" | "fish"));
        tokio::time::timeout(Duration::from_secs(10), async {
            loop {
                let marks = std::fs::read_dir(root.join("marks")).map(|dir| dir.count()).unwrap_or(0);
                if root.join("zsh/.zshrc").is_file() && (!integrated || marks == 1) { break; }
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        }).await.expect("the scripts and the secret file are written while the gate is held");
        assert!(!opening.is_finished());
        drop(gate);
        let R::TerminalOpen(opened) = tokio::time::timeout(Duration::from_secs(20), opening).await.expect("opened").expect("task").expect("open")
            else { panic!("terminal result") };
        assert_eq!(opened.shell_mark.is_some(), integrated);
        f.runtime.terminals.close(&opened.terminal_id).expect("close");
        assert_eq!(std::fs::read_dir(root.join("marks")).unwrap().count(), 0, "closing removes an unread secret file");
        f.runtime.shutdown().await;
    }

    /// A present workspace needs no restoration, so `terminal.open` never
    /// waits for the thread's action lock, which an accepted launch or Git
    /// mutation may hold for seconds. A removed worktree still waits for it.
    #[tokio::test]
    async fn terminal_open_does_not_wait_for_the_thread_action_lock() {
        let f = fixture();
        let repo = std::fs::canonicalize(f.dir.path()).expect("dir").join("locked");
        std::fs::create_dir(&repo).expect("repo");
        let git = |args: &[&str]| assert!(std::process::Command::new("git").arg("-C").arg(&repo).args(args).status().expect("git").success());
        git(&["init", "-q", "-b", "main"]);
        git(&["-c", "user.name=Noli", "-c", "user.email=noli@example.invalid", "commit", "-q", "--allow-empty", "-m", "init"]);
        let added = crate::sources::add_project(
            &f.runtime,
            ui::ProjectSource::LocalFolder { path: repo.to_string_lossy().into_owned(), create: false },
            settings(),
        ).await.expect("project");
        let thread = Box::pin(f.runtime.create_thread(Some(&added.project.id), None, true, None, settings())).await.expect("worktree thread");
        let supervisor = f.runtime.supervisor(&thread.id);
        let action = supervisor.action.lock().await;
        let open = || {
            let runtime = f.runtime.clone();
            let thread = thread.id.clone();
            tokio::spawn(async move { runtime.execute(UiCommand::TerminalOpen { thread_id: thread, cols: 80, rows: 24, shell_integration: true }).await })
        };
        let R::TerminalOpen(opened) = tokio::time::timeout(Duration::from_secs(10), open()).await
            .expect("opened while the action lock is held").expect("task").expect("open") else { panic!("terminal result") };
        f.runtime.terminals.close(&opened.terminal_id).expect("close");

        let worktree = std::path::PathBuf::from(&thread.workspace.path);
        git(&["worktree", "remove", "--force", worktree.to_str().expect("utf8")]);
        let restoring = open();
        tokio::time::sleep(Duration::from_millis(200)).await;
        assert!(!restoring.is_finished() && !worktree.exists(), "recreating the worktree waits for the action lock");
        drop(action);
        let R::TerminalOpen(opened) = tokio::time::timeout(Duration::from_secs(20), restoring).await
            .expect("opened").expect("task").expect("open") else { panic!("terminal result") };
        assert!(worktree.is_dir());
        f.runtime.terminals.close(&opened.terminal_id).expect("close");
        f.runtime.shutdown().await;
    }

    #[tokio::test]
    async fn deleting_running_turn_tombstones_then_stops() {
        let agent = Arc::new(FakeAgent::new());
        agent.queue_result(
            noli_adapter_fake::OpKind::Send,
            Ok(noli_protocol::OperationResult::Done),
        );
        let f = fixture_with_agent(
            Arc::new(noli_adapter_omp::LocalLauncher::default()),
            agent.clone(),
        );
        let folder = f.dir.path().join("running-project");
        std::fs::create_dir(&folder).expect("folder");
        let added = crate::sources::add_project(
            &f.runtime,
            ui::ProjectSource::LocalFolder {
                path: folder.to_string_lossy().into_owned(),
                create: false,
            },
            settings(),
        )
        .await
        .expect("project");
        let thread = added.thread.expect("thread").id;
        f.runtime
            .send(&thread, "work".into(), vec![], ui::PromptDelivery::Prompt)
            .await
            .expect("send");
        f.runtime.wait_accepted_effects(&thread).await.expect("prompt dispatched");
        assert_eq!(
            f.runtime.summary(&thread).expect("running").activity,
            ui::ThreadActivity::Running
        );
        f.runtime
            .delete_thread(&thread)
            .await
            .expect("delete running")
            .await
            .expect("background stop");
        assert!(
            agent
                .received()
                .iter()
                .any(|op| matches!(op, noli_protocol::Operation::Stop))
        );
        assert_eq!(f.runtime.live(&thread).process, ui::ProcessState::Exited);
        assert!(f.runtime.summary(&thread).is_err());
        let db = rusqlite::Connection::open(f.dir.path().join("noli.db")).expect("db");
        let unfinished: i64 = db.query_row("SELECT count(*) FROM operations WHERE thread_id = ?1 AND state IN ('pending', 'dispatch_started')", [&thread], |r| r.get(0)).expect("operations");
        assert_eq!(unfinished, 0);
    }

    #[tokio::test]
    async fn settling_and_archiving_stop_the_agent() {
        let commands: [fn(String) -> UiCommand; 2] = [
            |thread_id| UiCommand::ThreadsSettle { thread_id },
            |thread_id| UiCommand::ThreadsArchive { thread_id },
        ];
        for command in commands {
            let agent = Arc::new(FakeAgent::new());
            agent.queue_result(
                noli_adapter_fake::OpKind::Send,
                Ok(noli_protocol::OperationResult::Done),
            );
            let f = fixture_with_agent(
                Arc::new(noli_adapter_omp::LocalLauncher::default()),
                agent.clone(),
            );
            let folder = f.dir.path().join("put-away-project");
            std::fs::create_dir(&folder).expect("folder");
            let added = crate::sources::add_project(
                &f.runtime,
                ui::ProjectSource::LocalFolder {
                    path: folder.to_string_lossy().into_owned(),
                    create: false,
                },
                settings(),
            )
            .await
            .expect("project");
            let thread = added.thread.expect("thread").id;
            f.runtime
                .send(&thread, "work".into(), vec![], ui::PromptDelivery::Prompt)
                .await
                .expect("send");
            f.runtime.wait_accepted_effects(&thread).await.expect("prompt dispatched");
            assert_eq!(f.runtime.live(&thread).process, ui::ProcessState::Live);
            f.runtime
                .execute(command(thread.clone()))
                .await
                .expect("put away");
            wait_exited(&f.runtime, &thread).await;
            assert!(
                agent
                    .received()
                    .iter()
                    .any(|op| matches!(op, noli_protocol::Operation::Stop))
            );
            assert_eq!(f.runtime.live(&thread).process, ui::ProcessState::Exited);
        }
    }
    #[tokio::test]
    async fn snoozing_running_work_preserves_process_and_new_input_wakes_visibility() {
        let agent = Arc::new(FakeAgent::new());
        let mut capabilities = FakeAgent::default_capabilities();
        capabilities.set(
            noli_protocol::Capability::FollowUp,
            noli_protocol::CapabilityState::Available {
                detail: "snooze follow-up regression".into(),
            },
        );
        agent.set_capabilities(capabilities);
        agent.queue_result(
            noli_adapter_fake::OpKind::Send,
            Ok(noli_protocol::OperationResult::Done),
        );
        let f = fixture_with_agent(
            Arc::new(noli_adapter_omp::LocalLauncher::default()),
            agent.clone(),
        );
        let folder = f.dir.path().join("running-snooze");
        std::fs::create_dir(&folder).expect("folder");
        let added = crate::sources::add_project(
            &f.runtime,
            ui::ProjectSource::LocalFolder {
                path: folder.to_string_lossy().into_owned(),
                create: false,
            },
            settings(),
        )
        .await
        .expect("project");
        let thread = added.thread.expect("thread").id;
        f.runtime
            .send(&thread, "work".into(), vec![], ui::PromptDelivery::Prompt)
            .await
            .expect("send");
        f.runtime.wait_accepted_effects(&thread).await.expect("prompt dispatched");
        let until = crate::reactor::now_ms() + 3_600_000;
        let result = f
            .runtime
            .execute(UiCommand::ThreadsSnooze {
                thread_id: thread.clone(),
                until_ms: until,
            })
            .await
            .expect("snooze");
        assert!(
            matches!(result, R::ThreadsSnooze(summary) if summary.snoozed_until_ms == Some(until) && summary.activity == ui::ThreadActivity::Running)
        );
        assert_eq!(f.runtime.live(&thread).process, ui::ProcessState::Live);
        assert!(
            !agent
                .received()
                .iter()
                .any(|op| matches!(op, noli_protocol::Operation::Stop))
        );
        assert!(
            !f.runtime
                .settle_automatically(&thread, ui::SettleReason::Inactive, None)
                .await
                .expect("auto settle")
        );
        f.runtime
            .execute(UiCommand::ThreadsMarkRead {
                thread_id: thread.clone(),
            })
            .await
            .expect("read");
        assert_eq!(
            f.runtime
                .summary(&thread)
                .expect("summary")
                .snoozed_until_ms,
            Some(until)
        );
        f.runtime
            .send(&thread, "next".into(), vec![], ui::PromptDelivery::FollowUp)
            .await
            .expect("follow-up");
        let summary = f.runtime.summary(&thread).expect("awake");
        assert_eq!(summary.snoozed_until_ms, None);
        assert!(!summary.settlement.kept_active);
        assert!(
            !agent
                .received()
                .iter()
                .any(|op| matches!(op, noli_protocol::Operation::Stop))
        );
        f.runtime.core().rebuild_projections().expect("rebuild");
        assert_eq!(
            f.runtime
                .summary(&thread)
                .expect("replayed")
                .snoozed_until_ms,
            None
        );
    }

    #[tokio::test]
    async fn snooze_validates_deadlines_and_supports_drafts_rescheduling_and_idempotent_wake() {
        let f = fixture();
        let folder = f.dir.path().join("draft-snooze");
        std::fs::create_dir(&folder).expect("folder");
        let added = crate::sources::add_project(
            &f.runtime,
            ui::ProjectSource::LocalFolder {
                path: folder.to_string_lossy().into_owned(),
                create: false,
            },
            settings(),
        )
        .await
        .expect("project");
        let thread = added.thread.expect("thread").id;
        let before = f.runtime.core().head().expect("head");
        for until_ms in [
            i64::MIN,
            0,
            crate::reactor::now_ms() - 1,
            8_640_000_000_000_001,
            i64::MAX,
        ] {
            let failure = f
                .runtime
                .execute(UiCommand::ThreadsSnooze {
                    thread_id: thread.clone(),
                    until_ms,
                })
                .await
                .expect_err("invalid deadline");
            assert_eq!(failure.to_ui("test").class, ui::ErrorClass::Input);
            assert_eq!(failure.to_ui("test").code, "invalid_snooze_time");
            assert_eq!(f.runtime.core().head().expect("head"), before);
        }
        for until_ms in [crate::reactor::now_ms() + 60_000, 8_640_000_000_000_000] {
            let result = f
                .runtime
                .execute(UiCommand::ThreadsSnooze {
                    thread_id: thread.clone(),
                    until_ms,
                })
                .await
                .expect("snooze draft");
            assert!(
                matches!(result, R::ThreadsSnooze(summary) if summary.state == ui::ThreadState::Draft && summary.snoozed_until_ms == Some(until_ms))
            );
        }
        for _ in 0..2 {
            let result = f
                .runtime
                .execute(UiCommand::ThreadsUnsnooze {
                    thread_id: thread.clone(),
                })
                .await
                .expect("wake");
            assert!(
                matches!(result, R::ThreadsUnsnooze(summary) if summary.snoozed_until_ms.is_none())
            );
        }
        f.runtime
            .execute(UiCommand::ThreadsSnooze {
                thread_id: thread.clone(),
                until_ms: crate::reactor::now_ms() + 60_000,
            })
            .await
            .expect("snooze");
        let archived = f
            .runtime
            .execute(UiCommand::ThreadsArchive {
                thread_id: thread.clone(),
            })
            .await
            .expect("archive");
        assert!(
            matches!(archived, R::ThreadsArchive(summary) if summary.snoozed_until_ms.is_none())
        );
        for command in [
            UiCommand::ThreadsSnooze {
                thread_id: thread.clone(),
                until_ms: crate::reactor::now_ms() + 60_000,
            },
            UiCommand::ThreadsUnsnooze {
                thread_id: thread.clone(),
            },
        ] {
            let failure = f.runtime.execute(command).await.expect_err("archived");
            assert_eq!(failure.to_ui("test").code, "thread_archived");
        }
        f.runtime
            .execute(UiCommand::ThreadsDelete {
                thread_id: thread.clone(),
            })
            .await
            .expect("delete");
        for command in [
            UiCommand::ThreadsSnooze {
                thread_id: thread.clone(),
                until_ms: crate::reactor::now_ms() + 60_000,
            },
            UiCommand::ThreadsUnsnooze {
                thread_id: thread.clone(),
            },
        ] {
            assert_eq!(
                f.runtime
                    .execute(command)
                    .await
                    .expect_err("deleted")
                    .to_ui("test")
                    .code,
                "unknown_thread"
            );
        }
    }

    #[tokio::test]
    async fn completion_preserves_snooze_and_manual_settle_clears_it_and_stops() {
        let agent = Arc::new(FakeAgent::new());
        agent.queue_result(
            noli_adapter_fake::OpKind::Send,
            Ok(noli_protocol::OperationResult::Done),
        );
        let f = fixture_with_agent(
            Arc::new(noli_adapter_omp::LocalLauncher::default()),
            agent.clone(),
        );
        let folder = f.dir.path().join("completion-snooze");
        std::fs::create_dir(&folder).expect("folder");
        let added = crate::sources::add_project(
            &f.runtime,
            ui::ProjectSource::LocalFolder {
                path: folder.to_string_lossy().into_owned(),
                create: false,
            },
            settings(),
        )
        .await
        .expect("project");
        let thread = added.thread.expect("thread").id;
        f.runtime
            .send(&thread, "work".into(), vec![], ui::PromptDelivery::Prompt)
            .await
            .expect("send");
        f.runtime.wait_accepted_effects(&thread).await.expect("prompt dispatched");
        let until = crate::reactor::now_ms() + 3_600_000;
        f.runtime
            .execute(UiCommand::ThreadsSnooze {
                thread_id: thread.clone(),
                until_ms: until,
            })
            .await
            .expect("snooze");
        agent.push_event(noli_protocol::AgentEvent::TurnEnded {
            turn: None,
            end: noli_protocol::TurnEnd::Completed,
            error: None,
        });
        agent.push_event(noli_protocol::AgentEvent::SessionSettlement { settled: true });
        tokio::time::timeout(Duration::from_secs(5), async {
            while f.runtime.summary(&thread).expect("summary").activity != ui::ThreadActivity::Idle
            {
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        })
        .await
        .expect("completion");
        assert_eq!(
            f.runtime
                .summary(&thread)
                .expect("summary")
                .snoozed_until_ms,
            Some(until)
        );
        assert!(
            !f.runtime
                .settle_automatically(&thread, ui::SettleReason::ChangeMerged, None)
                .await
                .expect("auto settle")
        );
        assert!(
            !agent
                .received()
                .iter()
                .any(|op| matches!(op, noli_protocol::Operation::Stop))
        );
        let settled = f
            .runtime
            .execute(UiCommand::ThreadsSettle {
                thread_id: thread.clone(),
            })
            .await
            .expect("manual settle");
        assert!(
            matches!(settled, R::ThreadsSettle(summary) if summary.snoozed_until_ms.is_none() && summary.settlement.settled)
        );
        wait_exited(&f.runtime, &thread).await;
        assert!(
            agent
                .received()
                .iter()
                .any(|op| matches!(op, noli_protocol::Operation::Stop))
        );
        assert_eq!(f.runtime.live(&thread).process, ui::ProcessState::Exited);
        let snoozed = f
            .runtime
            .execute(UiCommand::ThreadsSnooze {
                thread_id: thread.clone(),
                until_ms: until,
            })
            .await
            .expect("snooze settled");
        assert!(
            matches!(snoozed, R::ThreadsSnooze(summary) if !summary.settlement.settled && summary.settlement.kept_active)
        );
        assert_eq!(
            f.runtime.live(&thread).process,
            ui::ProcessState::Exited,
            "snooze never restarts a stopped agent"
        );
    }
    #[tokio::test]
    async fn expired_snooze_remains_active_without_expiry_events_or_auto_settlement() {
        let f = fixture();
        let folder = f.dir.path().join("expired-snooze");
        std::fs::create_dir(&folder).expect("folder");
        let added = crate::sources::add_project(
            &f.runtime,
            ui::ProjectSource::LocalFolder {
                path: folder.to_string_lossy().into_owned(),
                create: false,
            },
            settings(),
        )
        .await
        .expect("project");
        let thread = added.thread.expect("thread").id;
        // Seed the accepted historical decision, not a new expired deadline.
        let historical = DecidedEvent::ThreadSnoozed { until_ms: 1 };
        let conn = rusqlite::Connection::open(f.dir.path().join("noli.db")).expect("historical database");
        conn.execute(
            "INSERT INTO events (thread_id, kind, event_version, payload, decided_or_observed, created_ms)
             VALUES (?1, ?2, 1, ?3, 'decided', 1)",
            rusqlite::params![thread, historical.kind(), serde_json::to_string(&historical).expect("event")],
        ).expect("historical snooze");
        drop(conn);
        let head = f.runtime.core().head().expect("head");
        f.runtime
            .core()
            .rebuild_projections()
            .expect("rebuild expired");
        let summary = f.runtime.summary(&thread).expect("expired summary");
        assert_eq!(
            summary.snoozed_until_ms,
            Some(1),
            "expiry is derived, not stored as a mutation"
        );
        assert!(!summary.settlement.settled);
        assert!(summary.settlement.kept_active);
        assert_eq!(f.runtime.core().head().expect("head"), head);
        assert_eq!(
            noli_forge::settle_decision(&noli_forge::SettleInput {
                now_ms: 4 * 86_400_000,
                latest_activity_ms: 10,
                activity: ui::ThreadActivity::Idle,
                archived: false,
                settlement: &summary.settlement,
                changes: &[],
                policy: noli_forge::SettlePolicy {
                    on_merge: true,
                    on_close: true,
                    after_days: Some(1)
                },
            }),
            None,
            "expiry returns active rather than immediately settling stale work"
        );
    }

    /// Holds one kind of operation until released, so a test can act while
    /// the process is starting or stopping.
    struct Held {
        inner: Arc<FakeAgent>,
        kind: noli_adapter_fake::OpKind,
        entered: Arc<tokio::sync::Notify>,
        release: Arc<tokio::sync::Semaphore>,
    }

    #[async_trait::async_trait]
    impl noli_protocol::Agent for Held {
        fn info(&self) -> noli_protocol::AdapterInfo {
            self.inner.info()
        }

        async fn execute(
            &self,
            op: noli_protocol::Operation,
        ) -> Result<noli_protocol::OperationResult, noli_protocol::AgentError> {
            if noli_adapter_fake::OpKind::of(&op) == self.kind {
                self.entered.notify_one();
                let _permit = self.release.acquire().await;
            }
            self.inner.execute(op).await
        }

        fn events(&self) -> futures::stream::BoxStream<'static, noli_protocol::AgentEvent> {
            self.inner.events()
        }
    }

    const PUT_AWAY: [fn(String) -> UiCommand; 3] = [
        |thread_id| UiCommand::ThreadsSettle { thread_id },
        |thread_id| UiCommand::ThreadsArchive { thread_id },
        |thread_id| UiCommand::ThreadsDelete { thread_id },
    ];

    /// A fixture whose agent holds `kind`, with one project thread and the
    /// live events it published.
    async fn held_fixture(kind: noli_adapter_fake::OpKind) -> (Fixture, Arc<FakeAgent>, Arc<tokio::sync::Notify>, Arc<tokio::sync::Semaphore>, String, Arc<parking_lot::Mutex<Vec<ui::LiveEvent>>>) {
        let agent = Arc::new(FakeAgent::new());
        agent.queue_result(
            noli_adapter_fake::OpKind::Send,
            Ok(noli_protocol::OperationResult::Done),
        );
        let entered = Arc::new(tokio::sync::Notify::new());
        let release = Arc::new(tokio::sync::Semaphore::new(0));
        let held = Arc::new(Held { inner: agent.clone(), kind, entered: entered.clone(), release: release.clone() });
        let events = Arc::new(parking_lot::Mutex::new(Vec::new()));
        let sink = events.clone();
        let f = make_fixture_live(
            Arc::new(noli_adapter_omp::LocalLauncher::default()),
            Arc::new(move |_| held.clone() as Arc<dyn noli_protocol::Agent>),
            Arc::new(move |_, event| sink.lock().push(event)),
        );
        let folder = f.dir.path().join("held-project");
        std::fs::create_dir(&folder).expect("folder");
        let added = crate::sources::add_project(
            &f.runtime,
            ui::ProjectSource::LocalFolder {
                path: folder.to_string_lossy().into_owned(),
                create: false,
            },
            settings(),
        )
        .await
        .expect("project");
        let thread = added.thread.expect("thread").id;
        (f, agent, entered, release, thread, events)
    }

    fn stopped(agent: &FakeAgent) -> bool {
        agent.received().iter().any(|op| matches!(op, noli_protocol::Operation::Stop))
    }

    /// A put-away command that arrives while OMP is starting replies at
    /// once. Its Stop runs after the prompt accepted before it (delete
    /// cancels the start): once everything settles no process remains, and
    /// Mark done still holds although that prompt dispatched after it.
    #[tokio::test]
    async fn put_away_during_start_stops_the_new_process() {
        for command in PUT_AWAY {
            let (f, agent, entered, release, thread, _) = held_fixture(noli_adapter_fake::OpKind::Start).await;
            f.runtime
                .send(&thread, "work".into(), vec![], ui::PromptDelivery::Prompt)
                .await
                .expect("send");
            tokio::time::timeout(Duration::from_secs(5), entered.notified())
                .await
                .expect("Start in flight");
            let command = command(thread.clone());
            let settling = matches!(command, UiCommand::ThreadsSettle { .. });
            tokio::time::timeout(Duration::from_secs(5), f.runtime.execute(command))
                .await
                .expect("put-away does not wait for the start")
                .expect("put away");
            release.add_permits(1);
            tokio::time::timeout(Duration::from_secs(5), async {
                while !stopped(&agent) { tokio::time::sleep(Duration::from_millis(5)).await; }
            })
            .await
            .expect("the starting process is stopped");
            let operations = agent.received();
            let stop = operations.iter().position(|op| matches!(op, noli_protocol::Operation::Stop));
            assert!(operations.iter().position(|op| matches!(op, noli_protocol::Operation::Start { .. })) < stop);
            let _ = f.runtime.wait_accepted_effects(&thread).await;
            assert!(!matches!(f.runtime.live(&thread).process, ui::ProcessState::Starting | ui::ProcessState::Live), "no process outlives the decision");
            // Delete cancels the held start, so it may never reach the agent.
            assert!(agent.received().iter().filter(|op| matches!(op, noli_protocol::Operation::Start { .. } | noli_protocol::Operation::Resume { .. })).count() <= 1, "nothing restarts after the Stop");
            if settling {
                assert!(f.runtime.summary(&thread).expect("summary").settlement.settled, "Mark done holds");
            }
        }
    }

    /// Input accepted after Mark done comes after its Stop in order, and
    /// keeps the thread: the Stop is skipped and the new prompt runs.
    #[tokio::test]
    async fn input_after_mark_done_keeps_the_thread_working() {
        let (f, agent, entered, release, thread, _) = held_fixture(noli_adapter_fake::OpKind::Start).await;
        agent.queue_result(noli_adapter_fake::OpKind::Send, Ok(noli_protocol::OperationResult::Done));
        f.runtime.send(&thread, "work".into(), vec![], ui::PromptDelivery::Prompt).await.expect("send");
        tokio::time::timeout(Duration::from_secs(5), entered.notified()).await.expect("Start in flight");
        f.runtime.execute(UiCommand::ThreadsSettle { thread_id: thread.clone() }).await.expect("Mark done");
        f.runtime.send(&thread, "more".into(), vec![], ui::PromptDelivery::Prompt).await.expect("later send");
        release.add_permits(1);
        f.runtime.wait_accepted_effects(&thread).await.expect("effects finish");
        assert!(!stopped(&agent), "the later prompt keeps the process");
        assert_eq!(f.runtime.live(&thread).process, ui::ProcessState::Live);
        assert!(!f.runtime.summary(&thread).expect("summary").settlement.settled);
    }

    /// Queue edits and settings changes after Mark done are not new input:
    /// its Stop still runs and the thread stays done.
    #[tokio::test]
    async fn queue_and_settings_changes_after_mark_done_still_stop() {
        let (f, agent, entered, release, thread, _) = held_fixture(noli_adapter_fake::OpKind::Start).await;
        f.runtime.send(&thread, "work".into(), vec![], ui::PromptDelivery::Prompt).await.expect("send");
        tokio::time::timeout(Duration::from_secs(5), entered.notified()).await.expect("Start in flight");
        let queued = f.runtime.queued_add(&thread, uuid::Uuid::now_v7().to_string(), "queued before".into(), None, vec![]).await.expect("queue");
        f.runtime.execute(UiCommand::ThreadsSettle { thread_id: thread.clone() }).await.expect("Mark done");
        f.runtime.queued_remove(&thread, &queued.id, f.runtime.thread_snapshot(&thread).unwrap().queued.revision).await.expect("remove queued");
        f.runtime.set_auto_compaction(&thread, Some(true)).await.expect("context change");
        release.add_permits(1);
        f.runtime.wait_accepted_effects(&thread).await.expect("effects finish");
        assert!(stopped(&agent), "Mark done stops the agent");
        assert!(!matches!(f.runtime.live(&thread).process, ui::ProcessState::Starting | ui::ProcessState::Live));
        assert!(f.runtime.summary(&thread).expect("summary").settlement.settled);
    }

    /// Archive, Mark done and delete acknowledge the durable decision while
    /// OMP's Stop is still blocked; the late exit frames of a deleted thread
    /// are dropped without an error notice.
    #[tokio::test]
    async fn put_away_acknowledges_before_a_gated_stop_completes() {
        for command in PUT_AWAY {
            let (f, agent, entered, release, thread, events) = held_fixture(noli_adapter_fake::OpKind::Stop).await;
            f.runtime
                .send(&thread, "work".into(), vec![], ui::PromptDelivery::Prompt)
                .await
                .expect("send");
            f.runtime.wait_accepted_effects(&thread).await.expect("prompt dispatched");
            assert_eq!(f.runtime.live(&thread).process, ui::ProcessState::Live);
            let command = command(thread.clone());
            let deleting = matches!(command, UiCommand::ThreadsDelete { .. });
            let archiving = matches!(command, UiCommand::ThreadsArchive { .. });
            // Worktree cleanup may hold the terminal gate across Git and the
            // network; the acknowledgment must not wait for it.
            let cleanup = f.runtime.terminal_gate.lock().await;
            tokio::time::timeout(Duration::from_secs(5), f.runtime.execute(command))
                .await
                .expect("put-away replies while Stop and the terminal gate are held")
                .expect("put away");
            drop(cleanup);
            tokio::time::timeout(Duration::from_secs(5), entered.notified())
                .await
                .expect("Stop dispatched after the reply");
            assert_eq!(f.runtime.live(&thread).process, ui::ProcessState::Live, "Stop is still blocked");
            match f.runtime.summary(&thread) {
                Err(_) => assert!(deleting),
                Ok(summary) if archiving => assert_eq!(summary.state, ui::ThreadState::Archived),
                Ok(summary) => assert!(summary.settlement.settled),
            }
            release.add_permits(1);
            wait_exited(&f.runtime, &thread).await;
            assert!(stopped(&agent));
            assert!(!events.lock().iter().any(|event| matches!(event, ui::LiveEvent::Notice { level: ui::NoticeLevel::Error, .. })),
                "late exit frames are dropped without an error");
        }
    }

    #[tokio::test]
    async fn finished_turn_with_unsettled_native_work_is_settling_not_running() {
        let agent = Arc::new(FakeAgent::new());
        let f = fixture_with_agent(
            Arc::new(noli_adapter_omp::LocalLauncher::default()),
            agent.clone(),
        );
        let folder = f.dir.path().join("settling-project");
        std::fs::create_dir(&folder).expect("folder");
        let added = crate::sources::add_project(
            &f.runtime,
            ui::ProjectSource::LocalFolder {
                path: folder.to_string_lossy().into_owned(),
                create: false,
            },
            settings(),
        )
        .await
        .expect("project");
        let thread = added.thread.expect("thread").id;
        f.runtime
            .send(&thread, "work".into(), vec![], ui::PromptDelivery::Prompt)
            .await
            .expect("send");
        let activity = |want: ui::ThreadActivity| {
            let runtime = f.runtime.clone();
            let thread = thread.clone();
            async move {
                tokio::time::timeout(Duration::from_secs(5), async {
                    while runtime.summary(&thread).expect("summary").activity != want {
                        tokio::time::sleep(Duration::from_millis(10)).await;
                    }
                })
                .await
                .unwrap_or_else(|_| panic!("never reached {want:?}"));
            }
        };
        activity(ui::ThreadActivity::Idle).await;
        agent.push_event(noli_protocol::AgentEvent::SessionSettlement { settled: false });
        activity(ui::ThreadActivity::Settling).await;
        // New native work outranks settling.
        agent.push_event(noli_protocol::AgentEvent::TurnStarted { turn: None });
        activity(ui::ThreadActivity::Running).await;
        agent.push_event(noli_protocol::AgentEvent::TurnEnded {
            turn: None,
            end: noli_protocol::TurnEnd::Completed,
            error: None,
        });
        activity(ui::ThreadActivity::Settling).await;
        agent.push_event(noli_protocol::AgentEvent::SessionSettlement { settled: true });
        activity(ui::ThreadActivity::Idle).await;
    }

    #[tokio::test]
    async fn list_commands_keeps_draft_and_delete_drains_live_session() {
        let agent = Arc::new(FakeAgent::new());
        let mut capabilities = FakeAgent::default_capabilities();
        capabilities.set(
            noli_protocol::Capability::SlashCommands,
            noli_protocol::CapabilityState::Available {
                detail: "fake".into(),
            },
        );
        agent.set_capabilities(capabilities);
        let f = fixture_with_agent(Arc::new(noli_adapter_omp::LocalLauncher::default()), agent);
        let folder = f.dir.path().join("draft-project");
        std::fs::create_dir(&folder).expect("folder");
        let added = crate::sources::add_project(
            &f.runtime,
            ui::ProjectSource::LocalFolder {
                path: folder.to_string_lossy().into_owned(),
                create: false,
            },
            settings(),
        )
        .await
        .expect("project");
        let thread = added.thread.expect("thread");
        let keep = folder.join("user-code.txt");
        std::fs::write(&keep, "preserved").expect("user file");
        f.runtime
            .execute(UiCommand::SessionCommands {
                thread_id: thread.id.clone(),
            })
            .await
            .expect("commands");
        assert_eq!(
            f.runtime.summary(&thread.id).expect("draft").state,
            ui::ThreadState::Draft
        );
        assert_eq!(f.runtime.live(&thread.id).process, ui::ProcessState::Live);
        f.runtime
            .execute(UiCommand::ThreadsDelete {
                thread_id: thread.id.clone(),
            })
            .await
            .expect("delete");
        wait_exited(&f.runtime, &thread.id).await;
        assert_eq!(f.runtime.live(&thread.id).process, ui::ProcessState::Exited);
        assert!(f.runtime.summary(&thread.id).is_err());
        assert!(
            f.runtime
                .execute(UiCommand::SessionCommands {
                    thread_id: thread.id.clone()
                })
                .await
                .is_err()
        );
        assert!(
            f.runtime
                .send(
                    &thread.id,
                    "resurrect".into(),
                    vec![],
                    ui::PromptDelivery::Prompt
                )
                .await
                .is_err()
        );
        assert_eq!(
            std::fs::read_to_string(keep).expect("retained code"),
            "preserved"
        );
        assert!(f.runtime.core().list_threads().expect("inbox").is_empty());
        let restarted = Core::open(&f.dir.path().join("noli.db")).expect("restart");
        assert!(
            restarted
                .thread(&noli_core::ThreadId::new(thread.id))
                .is_err()
        );
    }

    #[tokio::test]
    async fn gateway_commit_uses_staged_diff_and_records_usage_without_omp() {
        let f = fixture();
        let upstream = crate::background_tests::install(
            &f.runtime,
            crate::background_tests::text(
                "feat(titles): add automatic title selection\n\n- preserve manual titles",
            ),
        )
        .await;
        let folder = f.dir.path().join("commit-project");
        std::fs::create_dir(&folder).unwrap();
        for args in [
            vec!["init"],
            vec!["config", "user.name", "Noli Test"],
            vec!["config", "user.email", "noli@example.invalid"],
            vec!["commit", "--allow-empty", "-m", "initial"],
        ] {
            assert!(
                std::process::Command::new("git")
                    .args(args)
                    .current_dir(&folder)
                    .status()
                    .unwrap()
                    .success()
            );
        }
        let added = crate::sources::add_project(
            &f.runtime,
            ui::ProjectSource::LocalFolder {
                path: folder.to_string_lossy().into_owned(),
                create: false,
            },
            settings(),
        )
        .await
        .unwrap();
        let thread = added.thread.unwrap();
        std::fs::write(
            std::path::Path::new(&thread.workspace.path).join("feature.txt"),
            "Automatic title model selection\n",
        )
        .unwrap();
        assert!(
            std::process::Command::new("git")
                .args(["add", "feature.txt"])
                .current_dir(&thread.workspace.path)
                .status()
                .unwrap()
                .success()
        );
        std::fs::write(
            std::path::Path::new(&thread.workspace.path).join("unstaged.txt"),
            "not selected",
        )
        .unwrap();
        f.runtime
            .execute(UiCommand::WorkspaceCommit {
                thread_id: thread.id.clone(),
            })
            .await
            .expect("commit action");
        let output = std::process::Command::new("git")
            .args(["log", "-1", "--format=%s"])
            .current_dir(&thread.workspace.path)
            .output()
            .unwrap();
        let subject = String::from_utf8(output.stdout).unwrap();
        assert_eq!(
            subject.trim(),
            "feat(titles): added automatic title selection"
        );
        let body = std::process::Command::new("git")
            .args(["log", "-1", "--format=%B"])
            .current_dir(&thread.workspace.path)
            .output()
            .unwrap();
        assert_eq!(
            String::from_utf8(body.stdout).unwrap().trim(),
            "feat(titles): added automatic title selection\n\n- Preserve manual titles."
        );
        {
            let requests = upstream.requests.lock();
            assert_eq!(requests.len(), 1);
            assert_eq!(requests[0]["model"], "background-commit");
            let prompt = crate::background_tests::prompt(&requests[0]);
            assert!(prompt.contains("+Automatic title model selection"));
            assert!(!prompt.contains("not selected"));
        }
        crate::background_tests::assert_ledger(
            &f.runtime,
            noli_gateway::caller::Component::CommitMessage,
            &thread.id,
        );
        let committed = std::process::Command::new("git")
            .args(["show", "HEAD:feature.txt"])
            .current_dir(&thread.workspace.path)
            .output()
            .unwrap();
        assert!(committed.status.success());
        assert_eq!(committed.stdout, b"Automatic title model selection\n");
        let changes = f.runtime.workspace_state(&thread.id).await.unwrap().changes;
        assert_eq!(changes.len(), 1);
        assert_eq!(changes[0].path, "unstaged.txt");
        let failed = crate::background_tests::install(
            &f.runtime,
            vec![
                noli_gateway::canonical::StreamEvent::TextDelta {
                    index: 0,
                    text: "partial message".into(),
                },
                noli_gateway::canonical::StreamEvent::Error(
                    noli_gateway::canonical::GatewayError::Internal,
                ),
            ],
        )
        .await;
        assert!(f.runtime.commit_workspace(&thread.id).await.is_err());
        let unchanged = std::process::Command::new("git")
            .args(["rev-list", "--count", "HEAD"])
            .current_dir(&thread.workspace.path)
            .output()
            .unwrap();
        assert_eq!(String::from_utf8(unchanged.stdout).unwrap().trim(), "2");
        assert!(crate::background_tests::prompt(&failed.requests.lock()[0]).contains("+not selected"));
        let retry = crate::background_tests::install(
            &f.runtime,
            crate::background_tests::text("test: add remaining fixture"),
        )
        .await;
        f.runtime.commit_workspace(&thread.id).await.unwrap();
        assert!(
            f.runtime
                .workspace_state(&thread.id)
                .await
                .unwrap()
                .changes
                .is_empty()
        );
        assert!(f.runtime.commit_workspace(&thread.id).await.is_err());
        assert_eq!(
            retry.requests.lock().len(),
            1,
            "empty index does not call the model"
        );
        f.runtime
            .decide_thread(&thread.id, DecidedEvent::ThreadArchived)
            .await
            .unwrap();
        let error = f
            .runtime
            .commit_workspace(&thread.id)
            .await
            .unwrap_err()
            .to_ui("test");
        assert_eq!(error.code, "git_action_unavailable");
    }

    #[tokio::test]
    async fn gateway_commit_keeps_hidden_gitlink_selection_narrow() {
        let f = fixture();
        let root = f.dir.path().join("selected-link");
        std::fs::create_dir(&root).unwrap();
        git(&root, &["init", "-q"]);
        git(&root, &["config", "user.name", "Test"]);
        git(&root, &["config", "user.email", "test@example.invalid"]);
        git(&root, &["commit", "--allow-empty", "-qm", "initial"]);
        let first = git(&root, &["rev-parse", "HEAD"]);
        git(&root, &["commit", "--allow-empty", "-qm", "second"]);
        let second = git(&root, &["rev-parse", "HEAD"]);
        // A gitlink is the staged object tracked for a submodule. Construct it
        // directly to avoid a local-file submodule transport dependency.
        git(
            &root,
            &[
                "update-index",
                "--add",
                "--cacheinfo",
                &format!("160000,{first},sub"),
            ],
        );
        git(&root, &["commit", "-qm", "tracked gitlink"]);
        git(
            &root,
            &[
                "update-index",
                "--cacheinfo",
                &format!("160000,{second},sub"),
            ],
        );
        git(&root, &["config", "diff.ignoreSubmodules", "all"]);
        std::fs::write(root.join("unselected.txt"), "not selected\n").unwrap();
        assert!(git(&root, &["diff", "--cached"]).is_empty());
        assert_eq!(
            git(
                &root,
                &[
                    "diff",
                    "--cached",
                    "--name-only",
                    "--ignore-submodules=none"
                ]
            ),
            "sub"
        );
        let project = noli_core::ProjectId::new("gitlink-project");
        let thread = ThreadId::new("gitlink-thread");
        f.runtime
            .core()
            .decide(
                &thread,
                &[
                    DecidedEvent::ProjectAdded {
                        project_id: project.clone(),
                        name: "Gitlink".into(),
                        path: root.to_string_lossy().into_owned(),
                        is_git: true,
                        default_branch: None,
                    },
                    DecidedEvent::ThreadCreated {
                        project_id: Some(project),
                        title: "Gitlink".into(),
                        workspace: ui::Workspace {
                            kind: ui::WorkspaceKind::Checkout,
                            path: root.to_string_lossy().into_owned(),
                            branch: None,
                            base: None,
                        },
                        settings: settings(),
                    },
                ],
            )
            .unwrap();
        let upstream = crate::background_tests::install(
            &f.runtime,
            crate::background_tests::text("chore: updated dependency revision"),
        )
        .await;
        f.runtime
            .execute(UiCommand::WorkspaceCommit {
                thread_id: thread.to_string(),
            })
            .await
            .unwrap();
        assert_eq!(
            git(
                &root,
                &[
                    "diff-tree",
                    "--no-commit-id",
                    "--name-only",
                    "-r",
                    "HEAD",
                    "--ignore-submodules=none"
                ]
            ),
            "sub"
        );
        assert_eq!(
            git(&root, &["status", "--porcelain", "--", "unselected.txt"]),
            "?? unselected.txt"
        );
        let requests = upstream.requests.lock();
        assert_eq!(requests.len(), 1);
        let prompt = crate::background_tests::prompt(&requests[0]);
        assert!(prompt.contains(&format!("+Subproject commit {second}")));
        assert!(!prompt.contains("not selected"));
    }


    #[tokio::test]
    async fn gateway_generated_titles_are_saved_without_credentials_but_manual_titles_win() {
        let f = fixture();
        let upstream = crate::background_tests::install(&f.runtime, crate::background_tests::text("Configure automatic thread titles")).await;
        let managed = crate::managed_omp::ManagedRuntime::new(f.dir.path());
        let root = managed.state_root(&managed.selection().unwrap());
        let agent = crate::managed_omp::ManagedRuntime::paths_at(&root, "default").agent_dir;
        std::fs::create_dir_all(&agent).unwrap();
        let agent_db = agent.join("agent.db");
        rusqlite::Connection::open(&agent_db).unwrap().execute_batch("CREATE TABLE credentials (value TEXT);").unwrap();
        let before = std::fs::read(&agent_db).unwrap();
        let folder = f.dir.path().join("titles");
        std::fs::create_dir(&folder).unwrap();
        let added = crate::sources::add_project(
            &f.runtime,
            ui::ProjectSource::LocalFolder {
                path: folder.to_string_lossy().into_owned(),
                create: false,
            },
            settings(),
        )
        .await
        .unwrap();
        let thread = added.thread.unwrap().id;
        f.runtime
            .send(
                &thread,
                "Please add a selector for the title model".into(),
                vec![],
                ui::PromptDelivery::Prompt,
            )
            .await
            .unwrap();
        tokio::time::timeout(Duration::from_secs(5), async {
            while f.runtime.summary(&thread).unwrap().title != "Configure automatic thread titles" {
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        })
        .await
        .expect("generated title saved");
        crate::background_tests::assert_ledger(&f.runtime, noli_gateway::caller::Component::ThreadTitle, &thread);
        assert_eq!(std::fs::read(&agent_db).unwrap(), before);
        assert_eq!(upstream.requests.lock()[0]["model"], "background-title");
        let other = f
            .runtime
            .create_thread(Some(&added.project.id), None, false, None, settings())
            .await
            .unwrap()
            .id;
        f.runtime
            .send(
                &other,
                "Another first prompt".into(),
                vec![],
                ui::PromptDelivery::Prompt,
            )
            .await
            .unwrap();
        f.runtime
            .decide_thread(
                &other,
                DecidedEvent::ThreadRenamed {
                    title: "My manual title".into(),
                },
            )
            .await
            .unwrap();
        tokio::time::sleep(Duration::from_millis(500)).await;
        assert_eq!(f.runtime.summary(&other).unwrap().title, "My manual title");
        let custom = f
            .runtime
            .create_thread(
                Some(&added.project.id),
                Some("Already named".into()),
                false,
                None,
                settings(),
            )
            .await
            .unwrap()
            .id;
        f.runtime
            .send(
                &custom,
                "A first prompt".into(),
                vec![],
                ui::PromptDelivery::Prompt,
            )
            .await
            .unwrap();
        tokio::time::sleep(Duration::from_millis(500)).await;
        assert_eq!(f.runtime.summary(&custom).unwrap().title, "Already named");
    }

    fn settings() -> ui::ThreadSettings {
        ui::ThreadSettings { prewalk: None, auto_compaction: None, extended_context: None, approval: ui::ApprovalMode::AgentDefault, model: None,
        thinking: None,
        profile: None, }
    }

    #[tokio::test]
    async fn single_environment_selection_and_locking() {
        let f = fixture();
        let mut omp = ui::OmpSettings::default();
        omp.profiles.push(ui::OmpProfile {
            id: "work".into(),
            name: "Work".into(),
            source: ui::OmpProfileSource::Managed,
            enabled: true,
            config_files: Vec::new(),
        });
        omp.default_profile = "work".into();
        let mut persisted = f.runtime.core().settings().unwrap().0;
        persisted.omp = omp.clone();
        f.runtime.core().apply(None, &CommandId::generate(), vec![DecidedEvent::SettingsChanged { settings: persisted }], Vec::new()).unwrap();
        let added = f
            .runtime
            .add_local_project(
                f.dir.path().join("profiles").to_str().unwrap(),
                true,
                settings(),
            )
            .await
            .unwrap();
        let thread = added.thread.unwrap();
        assert_eq!(thread.settings.profile.as_deref(), Some("work"));
        assert_eq!(thread.settings.model, None);
        f.runtime
            .set_session(&thread.id, None, Some("auto".into()), None, None)
            .await
            .unwrap();
        assert!(
            f.runtime
                .core()
                .latest_binding(&ThreadId::new(&thread.id))
                .unwrap()
                .is_none()
        );
        assert_eq!(
            f.runtime
                .summary(&thread.id)
                .unwrap()
                .settings
                .thinking
                .as_deref(),
            Some("auto")
        );
        f.runtime
            .set_session(
                &thread.id,
                Some(Some("p/model".into())),
                None,
                None,
                None,
            )
            .await
            .unwrap();
        f.runtime
            .set_session(&thread.id, Some(None), None, None, None)
            .await
            .unwrap();
        let saved = f.runtime.summary(&thread.id).unwrap().settings;
        assert_eq!(saved.model, None);
        f.runtime
            .send(
                &thread.id,
                "profile regression".into(),
                Vec::new(),
                ui::PromptDelivery::Prompt,
            )
            .await
            .unwrap();
        let error = f
            .runtime
            .set_session(&thread.id, Some(None), None, None, Some("default".into()))
            .await
            .unwrap_err();
        assert_eq!(error.to_ui("test").code, "thread.environment_locked");
        // A thread references its identity before first launch too.
        let overlay = f.runtime.omp_setup.managed.profile_paths("work").unwrap()
            .config_root.join("other.yml");
        std::fs::create_dir_all(overlay.parent().unwrap()).unwrap();
        std::fs::write(&overlay, b"{}\n").unwrap();
        omp.profiles[1].config_files = vec![overlay.to_str().unwrap().into()];
        let work = f
            .runtime
            .create_thread(
                Some(&added.project.id),
                None,
                false,
                None,
                ui::ThreadSettings {
                    profile: Some("work".into()),
                    ..settings()
                },
            )
            .await
            .unwrap();
        assert!(
            f.runtime
                .core()
                .latest_binding(&ThreadId::new(&work.id))
                .unwrap()
                .is_none()
        );
        let error = f
            .runtime
            .patch_settings(ui::SettingsPatch {
                omp: Some(omp),
                ..Default::default()
            })
            .await
            .unwrap_err();
        assert_eq!(error.to_ui("test").code, "settings.environment_locked");
    }

    #[tokio::test]
    async fn single_environment_preserves_active_and_archived_native_identities_on_restart_rebuild() {
        let f = fixture();
        let mut persisted = f.runtime.core().settings().unwrap().0;
        persisted.omp.profiles[0].enabled = false;
        persisted.omp.profiles.push(ui::OmpProfile { id: "active-import".into(), enabled: true, ..persisted.omp.profiles[0].clone() });
        persisted.omp.default_profile = "active-import".into();
        f.runtime.core().apply(None, &CommandId::generate(), vec![DecidedEvent::SettingsChanged { settings: persisted.clone() }], Vec::new()).unwrap();
        assert!(f.runtime.profile_launcher("default").is_ok());
        for (id, archived) in [("historical-live", false), ("historical-archive", true)] {
            let thread = ThreadId::new(id);
            f.runtime.core().decide(&thread, &[
                DecidedEvent::ThreadCreated { project_id: None, title: id.into(), workspace: ui::Workspace { kind: ui::WorkspaceKind::Temporary, path: f.dir.path().to_string_lossy().into(), branch: None, base: None }, settings: ui::ThreadSettings { profile: None, ..settings() } },
                DecidedEvent::BindingActivated { binding_id: noli_core::BindingId::new(id), session: noli_protocol::NativeSessionId::new(id), handle: noli_protocol::ResumeHandle(serde_json::json!({"sessionId":id,"sessionFile":format!("/original/{id}.jsonl")})), parent: None, branched_from: None },
            ]).unwrap();
            if archived { f.runtime.core().decide(&thread, &[DecidedEvent::ThreadArchived]).unwrap(); }
        }
        f.runtime.load_model_catalog();
        assert_eq!(f.runtime.model_catalogs().keys().cloned().collect::<Vec<_>>(), vec!["active-import", "default"]);
        let error = f.runtime.native_control("default", ui::NativeControlRequest::Settings).await.unwrap_err();
        assert_eq!(error.to_ui("test").code, "native.environment_locked");
        let marker = f.runtime.omp_setup.managed.directory.join("onboarding-complete.json");
        crate::paths::write_atomic(&marker, &serde_json::to_vec(&serde_json::json!({"profile":"active-import","completed":true,"policy_revision":1})).unwrap(), 0o600).unwrap();
        let setup = f.runtime.ensure_automatic_onboarding().await.unwrap();
        assert_eq!(setup["profile"], "active-import"); assert_eq!(setup["completion"], true);
        assert_eq!(f.runtime.core().settings().unwrap().0.omp.profiles, persisted.omp.profiles);
        let before = f.runtime.core().profile_native_bindings("default").unwrap();
        let mut public = f.runtime.settings().await.unwrap().omp;
        assert_eq!(public.profiles.len(), 1);
        public.model_thinking.insert("p/model".into(), "high".into());
        f.runtime.patch_settings(ui::SettingsPatch { omp: Some(public), ..Default::default() }).await.unwrap();
        assert_eq!(f.runtime.core().settings().unwrap().0.omp.profiles, persisted.omp.profiles);
        assert_eq!(f.runtime.core().profile_native_bindings("default").unwrap(), before);
        let reopened = Core::open(&f.dir.path().join("noli.db")).unwrap();
        reopened.rebuild_projections().unwrap();
        assert_eq!(reopened.profile_native_bindings("default").unwrap(), before);
        assert_eq!(reopened.settings().unwrap().0.omp.profiles, persisted.omp.profiles);
        assert!(reopened.thread(&ThreadId::new("historical-archive")).unwrap().archived_ms.is_some());
        assert_eq!(f.runtime.initial_settings(settings()).unwrap().profile.as_deref(), Some("active-import"));
        assert!(f.runtime.initial_settings(ui::ThreadSettings { profile: Some("default".into()), ..settings() }).is_err());
    }



    #[tokio::test]
    async fn historical_environment_cannot_be_selected_or_disabled() {
        let f = fixture();
        let added = f
            .runtime
            .add_local_project(
                f.dir.path().join("effort").to_str().unwrap(),
                true,
                settings(),
            )
            .await
            .unwrap();
        let mut omp = ui::OmpSettings::default();
        omp.profiles.push(ui::OmpProfile {
            id: "paused".into(),
            name: "Paused".into(),
            enabled: true,
            source: ui::OmpProfileSource::Managed,
            config_files: Vec::new(),
        });
        let mut persisted = f.runtime.core().settings().unwrap().0;
        persisted.omp = omp.clone();
        f.runtime.core().apply(None, &CommandId::generate(), vec![DecidedEvent::SettingsChanged { settings: persisted }], Vec::new()).unwrap();
        let error = f.runtime.create_thread(Some(&added.project.id), Some("Historical".into()), false, None,
            ui::ThreadSettings { profile: Some("paused".into()), ..settings() }).await.unwrap_err();
        assert_eq!(error.to_ui("test").code, "thread.environment_locked");
        omp.profiles[1].enabled = false;
        let error = f.runtime.patch_settings(ui::SettingsPatch { omp: Some(omp), ..Default::default() }).await.unwrap_err();
        assert_eq!(error.to_ui("test").code, "settings.environment_locked");
    }

    #[tokio::test]
    async fn a_prompt_is_journaled_and_the_thread_returns_to_idle() {
        let f = fixture();
        let folder = f.dir.path().join("project");
        std::fs::create_dir(&folder).expect("project folder");
        git(&folder, &["init"]);
        git(&folder, &["commit", "--allow-empty", "-m", "initial"]);
        let added = f
            .runtime
            .execute(UiCommand::ProjectsAdd {
                source: ui::ProjectSource::LocalFolder {
                    path: folder.to_str().expect("utf8").into(),
                    create: false,
                },
                settings: settings(),
            })
            .await
            .expect("projects.add");
        let R::ProjectsAdd(added) = added else {
            panic!("unexpected result {added:?}");
        };
        assert!(added.project.is_git, "the fixture is a Git repository");
        let thread = added.thread.expect("a thread").id;
        let head = f.runtime.core().head().expect("head");

        f.runtime
            .execute(UiCommand::TurnsSend {
                thread_id: thread.clone(),
                turn_id: uuid::Uuid::now_v7().to_string(),
                text: "hello there".into(),
                context_source: None,
                images: vec![],
                delivery: ui::PromptDelivery::Prompt,
            })
            .await
            .expect("turns.send");

        // The fake ends the turn at once; its events are applied in the
        // background.
        tokio::time::timeout(Duration::from_secs(5), async {
            while f.runtime.summary(&thread).expect("summary").activity != ui::ThreadActivity::Idle
            {
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        })
        .await
        .expect("the thread returns to idle");

        let id = ThreadId::new(&thread);
        let entries = f
            .runtime
            .core()
            .journal_after(head, JournalFilter::Thread(&id), 1000)
            .expect("journal");
        assert!(
            entries
                .iter()
                .any(|e| matches!(e, JournalEntry::Timeline { .. })),
            "the prompt reached the journal: {entries:?}"
        );
        let snapshot = f.runtime.thread_snapshot(&thread).expect("snapshot");
        assert!(snapshot.items.iter().any(|item| matches!(
            &item.body,
            ui::TimelineBody::Prompt { text, .. } if text == "hello there"
        )));
        assert_eq!(snapshot.thread.title, "hello there");
        assert_eq!(snapshot.thread.activity, ui::ThreadActivity::Idle);
    }

    fn git(dir: &std::path::Path, args: &[&str]) -> String {
        let out = std::process::Command::new("git")
            .args([
                "-c",
                "user.name=Test",
                "-c",
                "user.email=test@example.invalid",
                "-c",
                "commit.gpgsign=false",
            ])
            .args(args)
            .current_dir(dir)
            .output()
            .expect("git");
        assert!(
            out.status.success(),
            "git {args:?}: {}",
            String::from_utf8_lossy(&out.stderr)
        );
        String::from_utf8(out.stdout)
            .expect("utf8")
            .trim()
            .to_owned()
    }


    #[tokio::test]
    async fn branch_listing_refreshes_and_prunes_remotes() {
        let f = fixture();
        let folder = f.dir.path().join("fresh-branches");
        let origin = f.dir.path().join("origin.git");
        let upstream = f.dir.path().join("upstream.git");
        std::fs::create_dir(&folder).unwrap();
        git(&folder, &["init", "-b", "main"]);
        git(&folder, &["commit", "--allow-empty", "-m", "main"]);
        let head = git(&folder, &["rev-parse", "HEAD"]);
        for (name, remote) in [("origin", &origin), ("upstream", &upstream)] {
            git(f.dir.path(), &["init", "--bare", remote.to_str().unwrap()]);
            git(&folder, &["remote", "add", name, remote.to_str().unwrap()]);
            git(&folder, &["push", name, "main", "main:deleted"]);
            git(&folder, &["fetch", name]);
        }
        git(&folder, &["branch", "deleted"]);
        let added = crate::sources::add_project(
            &f.runtime,
            ui::ProjectSource::LocalFolder { path: folder.to_string_lossy().into_owned(), create: false },
            settings(),
        ).await.unwrap();
        std::fs::write(folder.join("uncommitted.txt"), "keep me").unwrap();
        // Simulate remote changes without updating this checkout's tracking refs.
        for remote in [&origin, &upstream] {
            git(remote, &["update-ref", "-d", "refs/heads/deleted"]);
            git(remote, &["update-ref", "refs/heads/new", &head]);
        }
        // Even a narrow clone refspec and skipFetchAll must not hide remote branches.
        git(&folder, &["config", "remote.origin.fetch", "+refs/heads/main:refs/remotes/origin/main"]);
        git(&folder, &["config", "remote.upstream.skipFetchAll", "true"]);
        for _ in 0..2 {
            let R::ProjectsBranches(listed) = f.runtime.execute(UiCommand::ProjectsBranches {
                project_id: added.project.id.clone(),
            }).await.unwrap() else { panic!("unexpected result") };
            for name in ["origin", "upstream"] {
                assert!(listed.branches.iter().any(|b| b.reference == format!("refs/remotes/{name}/new")));
                assert!(!listed.branches.iter().any(|b| b.reference == format!("refs/remotes/{name}/deleted")));
            }
            assert!(listed.branches.iter().any(|b| b.reference == "refs/heads/deleted"));
            assert_eq!(listed.current.as_deref(), Some("refs/heads/main"));
            assert_eq!(git(&folder, &["rev-parse", "HEAD"]), head);
            assert_eq!(std::fs::read_to_string(folder.join("uncommitted.txt")).unwrap(), "keep me");
        }
        // A failed refresh must not masquerade as a fresh cached list.
        git(&folder, &["remote", "set-url", "upstream", f.dir.path().join("missing.git").to_str().unwrap()]);
        let error = f.runtime.execute(UiCommand::ProjectsBranches { project_id: added.project.id }).await.unwrap_err();
        assert_eq!(error.to_ui("test").code, "git_failed");
    }

    #[tokio::test]
    async fn a_worktree_starts_from_the_chosen_branch_and_records_it() {
        let f = fixture();
        let folder = f.dir.path().join("based");
        std::fs::create_dir(&folder).expect("project folder");
        git(&folder, &["init", "-b", "main"]);
        git(&folder, &["commit", "--allow-empty", "-m", "main"]);
        git(&folder, &["branch", "release"]);
        git(&folder, &["checkout", "-q", "release"]);
        git(&folder, &["commit", "--allow-empty", "-m", "release"]);
        let release = git(&folder, &["rev-parse", "HEAD"]);
        git(&folder, &["checkout", "-q", "main"]);
        let added = crate::sources::add_project(
            &f.runtime,
            ui::ProjectSource::LocalFolder {
                path: folder.to_string_lossy().into_owned(),
                create: false,
            },
            settings(),
        )
        .await
        .expect("add");
        let project = added.project.id;

        let R::ProjectsBranches(listed) = f
            .runtime
            .execute(UiCommand::ProjectsBranches {
                project_id: project.clone(),
            })
            .await
            .expect("projects.branches")
        else {
            panic!("unexpected result");
        };
        assert_eq!(listed.current.as_deref(), Some("refs/heads/main"));
        // The first thread's worktree branch is listed too; both fixtures are.
        let refs: Vec<_> = listed
            .branches
            .iter()
            .map(|b| b.reference.as_str())
            .collect();
        assert!(
            refs.contains(&"refs/heads/main") && refs.contains(&"refs/heads/release"),
            "{refs:?}"
        );

        let thread = f
            .runtime
            .create_thread(
                Some(&project),
                None,
                true,
                Some("refs/heads/release".into()),
                settings(),
            )
            .await
            .expect("worktree from release");
        assert!(thread.workspace.base.is_some(), "The chosen worktree base is retained");
        let path = std::path::Path::new(&thread.workspace.path);
        assert_eq!(git(path, &["rev-parse", "HEAD"]), release);
        assert_eq!(f.runtime.summary(&thread.id).expect("summary").workspace.base, thread.workspace.base,
            "the chosen base survives a reload from the store");

        let default = f
            .runtime
            .create_thread(Some(&project), None, true, None, settings())
            .await
            .expect("worktree from HEAD");
        assert_eq!(default.workspace.base.as_deref(), Some("main"));

        for bad in [
            "release",
            "nope",
            "--orphan",
            "refs/heads/main~1",
            "HEAD",
            "refs/tags/v1",
        ] {
            assert!(
                f.runtime
                    .create_thread(Some(&project), None, true, Some(bad.into()), settings())
                    .await
                    .is_err(),
                "{bad} must be rejected"
            );
        }
    }

    #[tokio::test]
    async fn a_local_branch_named_like_a_remote_one_is_not_confused_with_it() {
        let f = fixture();
        let folder = f.dir.path().join("collide");
        std::fs::create_dir(&folder).expect("project folder");
        git(&folder, &["init", "-b", "main"]);
        git(&folder, &["commit", "--allow-empty", "-m", "one"]);
        let older = git(&folder, &["rev-parse", "HEAD"]);
        git(&folder, &["commit", "--allow-empty", "-m", "two"]);
        let newer = git(&folder, &["rev-parse", "HEAD"]);
        // Both shorten to `origin/main`, at different commits.
        git(&folder, &["update-ref", "refs/remotes/origin/main", &newer]);
        git(&folder, &["branch", "origin/main", &older]);
        let added = crate::sources::add_project(
            &f.runtime,
            ui::ProjectSource::LocalFolder {
                path: folder.to_string_lossy().into_owned(),
                create: false,
            },
            settings(),
        )
        .await
        .expect("add");
        let project = added.project.id;

        let R::ProjectsBranches(listed) = f
            .runtime
            .execute(UiCommand::ProjectsBranches {
                project_id: project.clone(),
            })
            .await
            .expect("projects.branches")
        else {
            panic!("unexpected result");
        };
        let named: Vec<_> = listed
            .branches
            .iter()
            .filter(|b| b.name == "origin/main")
            .map(|b| (b.reference.as_str(), b.remote))
            .collect();
        assert_eq!(named.len(), 2, "{named:?}");
        assert!(named.contains(&("refs/heads/origin/main", false)));
        assert!(named.contains(&("refs/remotes/origin/main", true)));

        for (reference, tip) in [
            ("refs/remotes/origin/main", &newer),
            ("refs/heads/origin/main", &older),
        ] {
            let thread = f
                .runtime
                .create_thread(Some(&project), None, true, Some(reference.into()), settings())
                .await
                .expect(reference);
            let path = std::path::Path::new(&thread.workspace.path);
            assert_eq!(&git(path, &["rev-parse", "HEAD"]), tip, "{reference}");
        }
    }

    #[tokio::test]
    async fn a_repository_without_commits_falls_back_to_its_checkout() {
        let f = fixture();
        let folder = f.dir.path().join("unborn");
        let added = crate::sources::add_project(
            &f.runtime,
            ui::ProjectSource::LocalFolder {
                path: folder.to_string_lossy().into_owned(),
                create: true,
            },
            settings(),
        )
        .await
        .expect("a new Git folder gets a thread");
        let thread = added.thread.expect("thread");
        assert_eq!(thread.workspace.kind, ui::WorkspaceKind::Checkout);
        // An explicit base still has to exist.
        assert!(
            f.runtime
                .create_thread(
                    Some(&added.project.id),
                    None,
                    true,
                    Some("refs/heads/main".into()),
                    settings()
                )
                .await
                .is_err()
        );
    }

}
