//! Manual task Start uses native issue observations and the existing thread runtime.
use super::*;
use noli_ui_api::{TaskAttempt, TaskAttemptId, TaskSagaPhase as Phase};
use tokio_util::sync::CancellationToken;

/// Serializes one attempt's recovery and compensation. It is separate from the
/// thread's supervisor action lock so Stop and other thread actions never wait
/// behind provider reads or Git work. Attempt IDs are UUIDv7, so the map is global.
static SAGA_LOCKS: std::sync::LazyLock<parking_lot::Mutex<std::collections::HashMap<String, std::sync::Weak<tokio::sync::Mutex<()>>>>> =
    std::sync::LazyLock::new(Default::default);
async fn saga_lock(id: &TaskAttemptId) -> tokio::sync::OwnedMutexGuard<()> {
    let lock = {
        let mut locks = SAGA_LOCKS.lock();
        locks.retain(|_, lock| lock.strong_count() > 0);
        match locks.get(id.as_str()).and_then(std::sync::Weak::upgrade) {
            Some(lock) => lock,
            None => {
                let lock = Arc::new(tokio::sync::Mutex::new(()));
                locks.insert(id.as_str().to_owned(), Arc::downgrade(&lock));
                lock
            },
        }
    };
    lock.lock_owned().await
}

fn blocked(message: &str) -> Failure { Failure::conflict("task_saga_blocked", message) }
fn marker(attempt: &TaskAttempt) -> String { format!("noli-task:{}", attempt.association.attempt_id.as_str()) }
fn owner_path(attempt: &TaskAttempt) -> PathBuf { PathBuf::from(&attempt.workspace_path).with_extension("task-owner") }
/// Ownership receipts are fsynced files, so their I/O runs on the blocking pool.
async fn receipt_io<T: Send + 'static>(work: impl FnOnce() -> Result<T> + Send + 'static) -> Result<T> {
    tokio::task::spawn_blocking(work).await
        .map_err(|_| Failure::internal("task_owner_receipt", "Could not check the task ownership receipt."))?
}
/// Durably creates `path` holding `owner`. `false` when it already exists.
fn create_receipt(path: &std::path::Path, owner: &str) -> Result<bool> {
    use std::io::Write;
    match noli_platform::fs::open_options().write(true).create_new(true).open(path) {
        Ok(mut file) => {
            file.write_all(owner.as_bytes()).map_err(Failure::workspace_io)?;
            file.sync_all().map_err(Failure::workspace_io)?;
            Ok(true)
        },
        Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => Ok(false),
        Err(error) => Err(Failure::workspace_io(error)),
    }
}
fn seed(attempt: &TaskAttempt) -> Result<String> {
    let issue_id = match &attempt.association.provenance.issue.resource {
        ui::ForgeResourceId::Github { id, .. } | ui::ForgeResourceId::Gitlab { id, .. } => id,
        _ => return Err(blocked("The attempt does not identify a native issue.")),
    };
    // No title, body, URL, author display name or user-controlled instructions.
    serde_json::to_string(&serde_json::json!({
        "attempt_id": attempt.association.attempt_id,
        "issue_id": issue_id,
        "event_class": "task_started",
        "author_role": "system",
        "event_count": 1
    })).map_err(|_| Failure::internal("task_seed", "Could not encode task seed."))
}

impl Runtime {
    fn task_owned(&self, project: &str, id: &TaskAttemptId) -> Result<TaskAttempt> {
        let attempt = self.core.task_attempt(id)?.ok_or_else(|| blocked("This attempt no longer exists."))?;
        if attempt.association.project_id != project || attempt.association.machine_id != self.identity.server_id {
            return Err(blocked("Resume this attempt on its owning project and machine."));
        }
        self.project(project)?;
        Ok(attempt)
    }

    pub(crate) async fn task_list(self: &Arc<Self>, project_id: &str, issue: &ui::ForgeResourceHandle) -> Result<Vec<TaskAttempt>> {
        self.task_issue_observation(project_id, issue).await?;
        Ok(self.core.task_attempts_for_issue(issue)?.into_iter().filter(|a| a.association.project_id == project_id).collect())
    }

    async fn task_issue_observation(self: &Arc<Self>, project_id: &str, issue: &ui::ForgeResourceHandle) -> Result<ui::ForgeIssuesResponse> {
        let project = self.project(project_id)?;
        if project.repository.as_ref().and_then(|r| r.repository_ref()).as_ref() != Some(&issue.repository_ref()) {
            return Err(blocked("The issue does not belong to this project's native repository."));
        }
        self.forge_issues_request(&ui::ForgeReadOwner::Repository { repository: issue.repository_ref(), account: issue.account.clone() }, ui::ForgeIssuesRequest {
            read: ui::ForgeIssueRead::Detail { handle: issue.clone() }, offline: false,
        }, &CancellationToken::new()).await
    }

    pub(crate) async fn task_start(self: &Arc<Self>, request: ui::TaskStartRequest) -> Result<TaskAttempt> {
        self.task_start_with_policy(request, true, None, |_, _| Ok(())).await
    }

    /// Dispatcher and fleet policy can fence their real permit in the reservation transaction.
    /// This hook cannot bypass local writer admission or snapshot capture.
    pub(crate) async fn task_start_admitted<F>(self: &Arc<Self>, request: ui::TaskStartRequest, permit: F) -> Result<TaskAttempt>
    where F: FnOnce(&rusqlite::Transaction<'_>, &TaskAttempt) -> noli_core::Result<()> + Send {
        self.task_start_with_policy(request, false, None, permit).await
    }

    pub(super) async fn task_start_continue<F>(self: &Arc<Self>, request: &ui::TaskContinueRequest, permit: F) -> Result<TaskAttempt>
    where F: FnOnce(&rusqlite::Transaction<'_>, &TaskAttempt) -> noli_core::Result<()> + Send {
        self.task_start_with_policy(request.start.clone(), true, Some(request), permit).await
    }

    async fn task_start_with_policy<F>(self: &Arc<Self>, request: ui::TaskStartRequest, resume_prior: bool, continuation: Option<&ui::TaskContinueRequest>, permit: F) -> Result<TaskAttempt>
    where F: FnOnce(&rusqlite::Transaction<'_>, &TaskAttempt) -> noli_core::Result<()> + Send {
        let observed = self.task_issue_observation(&request.project_id, &request.issue).await?;
        let ui::ForgeIssueData::Detail(issue) = &observed.snapshot.data else { return Err(blocked("The provider did not return an issue.")); };
        if !issue.handle.same_resource(&request.issue) { return Err(blocked("The issue identity changed. Refresh before starting.")); }
        let project_before = self.project(&request.project_id)?;
        let (profile_before, settings) = {
            let _profiles = self.profile_gate.lock().await;
            (self.core.settings()?.0.omp, self.initial_settings(request.settings.clone())?)
        };
        let owner = ui::ForgeReadOwner::Repository { repository: issue.handle.repository_ref(), account: issue.handle.account.clone() };
        let authority = self.forge_read_authority(&owner).await?;
        let client = self.forge_accounts().client_for_repository(&authority.repository).await.map_err(Failure::forge)?;
        if client.cache_context(&authority.repository).await.map_err(Failure::forge)? != observed.context {
            return Err(blocked("The native issue authorization changed before reservation."));
        }
        if !project_before.is_git || project_before.clone.is_some() { return Err(blocked("Finish connecting this Git project before starting a task.")); }
        // Git runs before the machine-wide gates. The gated equality check below
        // rejects a project that changed while these subprocesses ran.
        let branches = workspace::branches(&self.host, &project_before).await?;
        if !branches.branches.iter().any(|branch| branch.reference == request.base)
            || !(request.base.starts_with("refs/heads/") || request.base.starts_with("refs/remotes/")) {
            return Err(blocked("Choose a full branch ref from this project's branches."));
        }
        let oid = workspace::git_checked(&self.host, &project_before.path, &["rev-parse", "--verify", &format!("{}^{{commit}}", request.base)]).await?;
        let base_oid = String::from_utf8(oid.stdout).map_err(|_| blocked("Git returned an invalid base object."))?.trim().to_owned();
        if !matches!(base_oid.len(), 40 | 64) || !base_oid.bytes().all(|b| b.is_ascii_hexdigit()) { return Err(blocked("Git returned an invalid base object.")); }
        let checkout = project_before.path.clone();
        let workspace_key = tokio::task::spawn_blocking(move || std::fs::canonicalize(checkout)).await
            .map_err(|_| Failure::internal("task_workspace_key", "Could not resolve the project checkout."))?
            .map_err(Failure::workspace_io)?.to_string_lossy().into_owned();
        let _projects = self.projects_gate.lock().await;
        let _profiles = self.profile_gate.lock().await;
        let project = self.project(&request.project_id)?;
        if project != project_before || self.core.settings()?.0.omp != profile_before
            || self.initial_settings(request.settings.clone())? != settings {
            return Err(blocked("The project or launch settings changed before reservation."));
        }
        let id = TaskAttemptId(uuid::Uuid::now_v7().to_string());
        let thread = ThreadId::generate();
        let short = thread.as_str().rsplit('-').next().ok_or_else(|| blocked("Could not allocate a thread ID."))?;
        let path = self.data_dir.join("worktrees").join(&project.id).join(short);
        let (_, revision) = noli_core::task_snapshots::task_snapshot_content(issue)?;
        let now = crate::reactor::now_ms();
        let candidate = TaskAttempt {
            role: request.role,
            association: ui::TaskAssociation {
                attempt_id: id, issue: issue.handle.clone(),
                provenance: ui::TaskIssueProvenance { issue: issue.handle.clone(), context: observed.context.clone(), snapshot_revision: revision.key(), fetched_ms: observed.snapshot.fetched_ms },
                machine_id: self.identity.server_id.clone(), project_id: project.id.clone(), thread_id: thread.to_string(), workspace: None,
            },
            phase: Phase::Reserved, revision: 0, base: request.base, base_oid,
            branch: format!("noli/{short}"), workspace_path: path.to_str().ok_or_else(|| blocked("The workspace path is not UTF-8."))?.into(),
            branch_created: false, worktree_created: false, thread_created: false, seed_created: false, watcher_id: None,
            settings, created_ms: now, updated_ms: now, blocked_reason: None,
        };
        // Repository derivation and ensure_current only recapture local state.
        // Never reacquire a provider client while either machine-wide gate is held.
        if self.derive_forge_read_authority(&owner).await? != authority {
            return Err(blocked("The native repository source changed before reservation."));
        }
        client.ensure_current().await.map_err(Failure::forge)?;
        let admit = |tx: &rusqlite::Transaction<'_>, attempt: &TaskAttempt| {
            let id = &attempt.association.attempt_id;
            noli_core::task_admission::reserve_in(tx, id, &noli_core::task_saga::resolve_task_key_in(tx, &attempt.association.issue)?, &workspace_key, attempt.role, now)?;
            noli_core::task_snapshots::task_snapshot_start_in(tx, attempt, issue, &observed.context, observed.snapshot.fetched_ms)?;
            permit(tx, attempt)
        };
        let attempt = match continuation {
            Some(request) => self.core.task_attempt_reserve_continue(&candidate, request, admit)?,
            None => self.core.task_attempt_reserve(&candidate, admit)?,
        };
        if !resume_prior && attempt.association.attempt_id != candidate.association.attempt_id {
            return Err(blocked("An existing attempt owns this Start slot. Automatic dispatch cannot adopt or resume it."));
        }
        drop(_profiles);
        drop(_projects);
        self.task_resume(&project.id, &attempt.association.attempt_id).await
    }

    fn task_commit(&self, mut attempt: TaskAttempt, phase: Phase) -> Result<TaskAttempt> {
        attempt.phase = phase;
        attempt.updated_ms = crate::reactor::now_ms();
        attempt.blocked_reason = None;
        Ok(self.core.task_attempt_advance(attempt.revision, &attempt, |tx, record| {
            match record.phase {
                Phase::Active => { noli_core::task_admission::activate_in(tx, &record.association.attempt_id, record.updated_ms)?; },
                Phase::Compensated => {
                    noli_core::task_admission::release_in(tx, &record.association.attempt_id, record.updated_ms)?;
                    noli_core::task_saga::release_start_in(tx, &record.association.attempt_id)?;
                },
                _ => {},
            }
            Ok(())
        })?)
    }

    pub(crate) async fn task_resume(self: &Arc<Self>, project_id: &str, id: &TaskAttemptId) -> Result<TaskAttempt> {
        let initial = self.task_owned(project_id, id)?;
        if initial.phase == Phase::Compensated { return Err(blocked("This attempt was compensated. Start a new attempt.")); }
        if initial.phase == Phase::Compensating { return self.task_compensate(project_id, id).await; }
        // One attempt's recovery and compensation share a per-attempt saga lock.
        // The thread's action lock is taken only for the short local watcher
        // install below, so Stop never waits behind provider reads or Git. Stop is
        // fenced by admission state: activation, watcher install and seed dispatch
        // each re-check the durable admission in the same step that commits.
        let _saga = saga_lock(id).await;
        let sup = self.supervisor(&initial.association.thread_id);
        let mut attempt = self.task_owned(project_id, id)?;
        self.task_recovery_admission(&attempt)?;
        let project_before = self.project(project_id)?;
        let profile_before = self.core.settings()?.0.omp;
        let cancel = self.omp_setup.shutdown.child_token();
        let result = async {
            let snapshot = self.task_snapshot_refresh_saga(project_id, id, &cancel).await?;
            attempt = self.task_owned(project_id, id)?;
            if snapshot.status.availability != ui::TaskSnapshotAvailability::Available {
                return Err(blocked("The issue is deleted, unavailable or no longer readable by the acting account. This same attempt remains reserved for recovery or compensation."));
            }
            if attempt.role == ui::TaskAttemptRole::Writer {
                if attempt.phase == Phase::Reserved { self.task_coordinate_default(&attempt.association, &cancel).await?; }
                else { self.task_coordinate_resume(&attempt.association, &cancel).await?; }
            }
            let owner = ui::ForgeReadOwner::Repository { repository: attempt.association.issue.repository_ref(), account: attempt.association.issue.account.clone() };
            let authority = self.forge_read_authority(&owner).await?;
            let client = self.forge_accounts().client_for_repository(&authority.repository).await.map_err(Failure::forge)?;
            if client.cache_context(&authority.repository).await.map_err(Failure::forge)? != snapshot.status.context {
                return Err(blocked("The native authorization changed during recovery."));
            }
            let unchanged = |attempt: &TaskAttempt| -> Result<bool> {
                let mut project = self.project(project_id)?;
                // A seed launch can discover a Push binding and notify this project
                // while another recovery reads the unchanged Fetch source. Compare
                // every project field, not that unrelated notification revision;
                // the exact attempt, launch settings and native authority stay fenced.
                project.revision = project_before.revision;
                Ok(self.task_owned(project_id, id)? == *attempt && project == project_before
                    && self.core.settings()?.0.omp == profile_before)
            };
            // Branch and worktree creation run without the machine-wide gates.
            // Their intent is durable before Git, and the gated re-check below
            // rejects a project, source or profile change before thread publication.
            if matches!(attempt.phase, Phase::Reserved | Phase::Branch) {
                if !unchanged(&attempt)? || self.derive_forge_read_authority(&owner).await? != authority {
                    return Err(blocked("The attempt, source or launch settings changed during recovery."));
                }
                self.task_recovery_admission(&attempt)?;
                self.task_git_steps(&project_before, &mut attempt).await?;
            }
            {
                let (_projects, [location]) = self.lock_projects_resolved([&attempt.workspace_path]).await?;
                let _profiles = self.profile_gate.lock().await;
                if !unchanged(&attempt)? || self.derive_forge_read_authority(&owner).await? != authority {
                    return Err(blocked("The attempt, source or launch settings changed during recovery."));
                }
                client.ensure_current().await.map_err(Failure::forge)?;
                self.task_recovery_admission(&attempt)?;
                self.task_publish_steps(&project_before, &mut attempt, location.as_deref())?;
            }
            if attempt.phase == Phase::Seed {
                let request = ui::TaskWatcherInstall { association: attempt.association.clone() };
                let prepared = self.task_watch_prepare(&request).await?;
                // Install recaptures only local state; Stop's action lock is held briefly.
                let _action = sup.action.lock().await;
                let _projects = self.projects_gate.lock().await;
                let _profiles = self.profile_gate.lock().await;
                if !unchanged(&attempt)? {
                    return Err(blocked("The attempt, project or launch settings changed before watcher installation."));
                }
                self.task_recovery_admission(&attempt)?;
                attempt.watcher_id = Some(self.task_watch_install(&request, &prepared).await?);
                attempt = self.task_commit(attempt.clone(), Phase::Watcher)?;
                attempt = self.task_commit(attempt.clone(), Phase::Active)?;
            }
            Ok(())
        }.await;
        if let Err(error) = result {
            self.task_record_blocked(project_id, attempt, &error)?;
            return Err(error);
        }
        drop(_saga);
        self.task_dispatch_seed(&attempt).await?;
        // Seed admission need not wait for TurnStarted on the native event stream.
        // Saga and seed action locks are released before publication is queued.
        self.task_progress_changed(&attempt.association.thread_id)?;
        Ok(attempt)
    }

    /// Records why a saga step stopped part-way, so the attempt reads as
    /// needing Resume or Compensate instead of still in progress. A record a
    /// concurrent writer changed since `attempt` was read is left as it is.
    fn task_record_blocked(&self, project_id: &str, mut attempt: TaskAttempt, error: &Failure) -> Result<()> {
        if self.task_owned(project_id, &attempt.association.attempt_id)?.revision != attempt.revision { return Ok(()); }
        attempt.blocked_reason = Some(error.to_string());
        attempt.updated_ms = crate::reactor::now_ms();
        self.core.task_attempt_advance(attempt.revision, &attempt, |_, _| Ok(()))?;
        Ok(())
    }

    fn task_recovery_admission(&self, attempt: &TaskAttempt) -> Result<()> {
        let admission = self.core.task_admission(&attempt.association.attempt_id)?.ok_or_else(|| blocked("The attempt has no durable admission."))?;
        if !matches!(admission.state, ui::TaskAdmissionState::Reserved | ui::TaskAdmissionState::Active)
            || matches!(attempt.phase, Phase::Compensating | Phase::Compensated) {
            return Err(blocked("A stopped, uncertain or compensated attempt cannot resume execution."));
        }
        Ok(())
    }

    async fn task_git_steps(self: &Arc<Self>, project: &ui::Project, attempt: &mut TaskAttempt) -> Result<()> {
        if attempt.phase == Phase::Reserved {
            self.task_create_branch(project, attempt).await?;
            *attempt = self.task_commit(attempt.clone(), Phase::Branch)?;
        }
        if attempt.phase == Phase::Branch {
            self.task_create_worktree(project, attempt).await?;
            *attempt = self.task_commit(attempt.clone(), Phase::Worktree)?;
        }
        Ok(())
    }

    /// Local publication only: no Git, provider or other slow work. `location`
    /// is the worktree path's identity from [`Self::lock_projects_resolved`].
    fn task_publish_steps(self: &Arc<Self>, project: &ui::Project, attempt: &mut TaskAttempt, location: Option<&std::path::Path>) -> Result<()> {
        if attempt.phase == Phase::Worktree {
            let workspace = ui::Workspace { kind: ui::WorkspaceKind::Worktree, path: attempt.workspace_path.clone(), branch: Some(attempt.branch.clone()), base: Some(attempt.base.clone()) };
            let thread = ThreadId::new(&attempt.association.thread_id);
            match self.core.thread(&thread) {
                Ok(existing) if existing.workspace == workspace && existing.project_id.as_deref() == Some(&project.id) => {},
                Ok(_) => return Err(blocked("The reserved thread ID belongs to a different workspace.")),
                Err(noli_core::CoreError::UnknownThread(_)) => self.publish_created_thread(&thread, Some(project), "Task".into(), workspace.clone(), attempt.settings.clone(), location)?,
                Err(error) => return Err(error.into()),
            }
            attempt.thread_created = true;
            attempt.association.workspace = Some(workspace);
            *attempt = self.task_commit(attempt.clone(), Phase::Thread)?;
        }
        if attempt.phase == Phase::Thread {
            seed(attempt)?;
            attempt.seed_created = true;
            *attempt = self.task_commit(attempt.clone(), Phase::Seed)?;
        }
        if attempt.phase == Phase::Watcher { *attempt = self.task_commit(attempt.clone(), Phase::Active)?; }
        Ok(())
    }

    async fn task_create_branch(&self, project: &ui::Project, attempt: &mut TaskAttempt) -> Result<()> {
        if self.task_branch_owned(project, attempt).await? { attempt.branch_created = true; return Ok(()); }
        let original = attempt.branch.clone();
        let original_path = attempt.workspace_path.clone();
        for suffix in 0..1000 {
            let branch = if suffix == 0 { original.clone() } else { format!("{original}-{suffix}") };
            let path = if suffix == 0 { original_path.clone() } else { format!("{original_path}-{suffix}") };
            let branches = workspace::branches(&self.host, project).await?;
            if branches.branches.iter().any(|b| b.reference == format!("refs/heads/{branch}") || b.reference.strip_prefix("refs/remotes/").and_then(|r| r.split_once('/')).is_some_and(|(_, r)| r == branch))
                || std::fs::symlink_metadata(&path).is_ok() || PathBuf::from(&path).with_extension("task-owner").exists() { continue; }
            attempt.branch = branch;
            attempt.workspace_path = path;
            // Intent is durable before Git. Reflog creation is the ownership receipt.
            *attempt = self.task_commit(attempt.clone(), Phase::Reserved)?;
            let zero = "0".repeat(attempt.base_oid.len());
            let reference = format!("refs/heads/{}", attempt.branch);
            let output = workspace::git(&self.host, &project.path, &["update-ref", "--create-reflog", "-m", &marker(attempt), &reference, &attempt.base_oid, &zero]).await?;
            if !output.success() { return Err(blocked("The branch changed during creation. Resume to choose a safe suffix.")); }
            attempt.branch_created = true;
            return Ok(());
        }
        Err(blocked("No unused task branch name is available."))
    }

    async fn task_branch_owned(&self, project: &ui::Project, attempt: &TaskAttempt) -> Result<bool> {
        let reference = format!("refs/heads/{}", attempt.branch);
        let log = workspace::git(&self.host, &project.path, &["reflog", "show", "--format=%H %gs", &reference]).await?;
        if !log.success() { return Ok(false); }
        let receipt = format!("{} {}", attempt.base_oid, marker(attempt));
        let text = String::from_utf8_lossy(&log.stdout);
        Ok(!log.truncated && text.lines().last() == Some(receipt.as_str())
            && text.lines().next().and_then(|line| line.split_once(' ')).is_some_and(|(oid, _)| oid == attempt.base_oid))
    }

    async fn task_create_worktree(&self, project: &ui::Project, attempt: &mut TaskAttempt) -> Result<()> {
        if !self.task_branch_owned(project, attempt).await? { return Err(blocked("The task branch ownership receipt is missing.")); }
        let owner = owner_path(attempt);
        let id = attempt.association.attempt_id.as_str().to_owned();
        receipt_io(move || {
            if let Some(parent) = owner.parent() { std::fs::create_dir_all(parent).map_err(Failure::workspace_io)?; }
            if !create_receipt(&owner, &id)? && noli_platform::fs::read_to_string(&owner).map_err(Failure::workspace_io)? != id {
                return Err(blocked("The worktree path has another owner."));
            }
            Ok(())
        }).await?;
        if std::fs::symlink_metadata(&attempt.workspace_path).is_ok() {
            self.task_check_worktree(project, attempt).await?;
            if workspace::population_marker(&attempt.workspace_path).exists() { return Err(blocked("Worktree population was interrupted. Compensate this attempt before starting again.")); }
        } else {
            workspace::create_worktree(&self.host, &project.path, &attempt.workspace_path,
                &["-c", "submodule.recurse=false", "worktree", "add", "--lock", "--reason", &marker(attempt), "--", &attempt.workspace_path, &attempt.branch],
                None, self.core.settings()?.0.submodule_policy).await?;
        }
        self.task_check_worktree(project, attempt).await?;
        attempt.worktree_created = true;
        Ok(())
    }

    async fn task_check_worktree(&self, project: &ui::Project, attempt: &TaskAttempt) -> Result<()> {
        let (owner, worktree, id) = (owner_path(attempt), attempt.workspace_path.clone(), attempt.association.attempt_id.as_str().to_owned());
        receipt_io(move || {
            if noli_platform::fs::read_to_string(owner).map_err(Failure::workspace_io)? != id
                || std::fs::symlink_metadata(&worktree).map_err(Failure::workspace_io)?.file_type().is_symlink() {
                return Err(blocked("The task worktree ownership changed."));
            }
            Ok(())
        }).await?;
        let inventory = workspace::git_checked(&self.host, &project.path, &["worktree", "list", "--porcelain", "-z"]).await?;
        let registered_path = std::fs::canonicalize(&attempt.workspace_path).map_err(Failure::workspace_io)?;
        let registered_path = registered_path.to_str().ok_or_else(|| blocked("The worktree path is not UTF-8."))?;
        let worktree_field = format!("worktree {registered_path}");
        let branch_field = format!("branch refs/heads/{}", attempt.branch);
        let lock_field = format!("locked {}", marker(attempt));
        let mut found = false;
        let mut current_path = false;
        let mut locked_by_attempt = false;
        for field in inventory.stdout.split(|b| *b == 0) {
            if field.is_empty() { current_path = false; }
            if field == worktree_field.as_bytes() { current_path = true; }
            if current_path && field == branch_field.as_bytes() { found = true; }
            if current_path && field == lock_field.as_bytes() { locked_by_attempt = true; }
        }
        if inventory.truncated || !found { return Err(blocked("The registered worktree no longer matches the attempt.")); }
        let git_dir = workspace::git_checked(&self.host, &attempt.workspace_path, &["rev-parse", "--absolute-git-dir"]).await?;
        let git_dir = String::from_utf8(git_dir.stdout).map_err(|_| blocked("The worktree Git directory is not UTF-8."))?;
        let receipt = PathBuf::from(git_dir.trim_end_matches('\n')).join("noli-task-owner");
        let id = attempt.association.attempt_id.as_str().to_owned();
        receipt_io(move || {
            if locked_by_attempt { create_receipt(&receipt, &id)?; }
            if std::fs::symlink_metadata(&receipt).map_err(Failure::workspace_io)?.file_type().is_symlink()
                || noli_platform::fs::read_to_string(&receipt).map_err(Failure::workspace_io)? != id {
                return Err(blocked("The worktree was not created by this attempt."));
            }
            Ok(())
        }).await
    }

    async fn task_dispatch_seed(self: &Arc<Self>, attempt: &TaskAttempt) -> Result<()> {
        if attempt.phase != Phase::Active { return Ok(()); }
        let thread = &attempt.association.thread_id;
        let sup = self.thread_supervisor(thread)?;
        let _action = Self::lock_settled(&sup).await;
        let admission = self.core.task_admission(&attempt.association.attempt_id)?.ok_or_else(|| blocked("The task has no writer admission."))?;
        self.core.task_admission_assert_active(&attempt.association.attempt_id, admission.revision)?;
        if self.core.has_turns(&ThreadId::new(thread))? { return Ok(()); }
        self.send_locked(thread, &sup, seed(attempt)?, Some(String::new()), Vec::new(), ui::PromptDelivery::Prompt, false, None, None, None, None).await?;
        Ok(())
    }

    /// Recovery does not send prompts or create a competing continuation scheduler.
    /// Attempts already marked by an earlier start are left untouched.
    pub(super) fn recover_task_sagas(&self) {
        let reason = "Task creation was interrupted. Resume or compensate this attempt.";
        if let Err(error) = self.core.task_attempts_mark_interrupted(reason, crate::reactor::now_ms()) {
            tracing::warn!(error=%error, "task saga recovery requires attention");
        }
    }

    pub(crate) async fn task_compensate(self: &Arc<Self>, project_id: &str, id: &TaskAttemptId) -> Result<TaskAttempt> {
        let initial = self.task_owned(project_id, id)?;
        let _saga = saga_lock(id).await;
        let sup = self.supervisor(&initial.association.thread_id);
        let thread_id = ThreadId::new(&initial.association.thread_id);
        // Decide and commit Compensating under the thread action lock and
        // `projects_gate`, then release both for Git. The worktree path claim
        // keeps launch, terminal open and thread publication off it meanwhile.
        let (attempt, project, thread_exists, claim, unwatched) = {
            let _action = sup.action.lock().await;
            let _projects = self.projects_gate.lock().await;
            let attempt = self.task_owned(project_id, id)?;
            if attempt.phase == Phase::Compensated { return Ok(attempt); }
            if attempt.phase == Phase::Active { return Err(blocked("A started task must be stopped through its thread. Its history and worktree are retained.")); }
            let project = self.project(project_id)?;
            let thread_exists = self.task_compensation_thread(&attempt, project_id, &thread_id, &sup)?;
            let claim = self.claim_worktree_removal(&attempt.workspace_path)?;
            // Committing Compensating clears any earlier blocked reason. Every
            // failure from here on is recorded again below, so a refused
            // removal shows as needing recovery, not as removing forever.
            let attempt = self.task_commit(attempt, Phase::Compensating)?;
            //185's group token is the canonical attempt ID, including after a lost install commit.
            let unwatched = self.task_watch_remove(id, id.as_str()).await;
            (attempt, project, thread_exists, claim, unwatched)
        };
        let removed = async {
            unwatched?;
            if std::fs::symlink_metadata(&attempt.workspace_path).is_ok() {
                self.task_check_worktree(&project, &attempt).await?;
                let head = workspace::git_checked(&self.host, &attempt.workspace_path, &["rev-parse", "--verify", "HEAD"]).await?;
                if String::from_utf8_lossy(&head.stdout).trim() != attempt.base_oid { return Err(blocked("The worktree contains commits to preserve. Compensation left it untouched.")); }
                let status = workspace::git_checked(&self.host, &attempt.workspace_path, &["status", "--porcelain", "--untracked-files=all", "--ignored"]).await?;
                if status.truncated || !status.stdout.is_empty() { return Err(blocked("The task worktree has files to preserve. Compensation left it untouched.")); }
                let unlocked = workspace::git(&self.host, &project.path, &["worktree", "unlock", "--", &attempt.workspace_path]).await?;
                if !unlocked.success() {
                    // A previous compensation may have unlocked before a crash; its Git-dir receipt survives.
                    self.task_check_worktree(&project, &attempt).await?;
                }
                workspace::git_checked(&self.host, &project.path, &["worktree", "remove", "--", &attempt.workspace_path]).await?;
            }
            if self.task_branch_owned(&project, &attempt).await? {
                // Compare-and-delete refuses a branch changed by a user or native turn.
                workspace::git_checked(&self.host, &project.path, &["update-ref", "-d", &format!("refs/heads/{}", attempt.branch), &attempt.base_oid]).await?;
            } else if attempt.branch_created {
                let exists = workspace::git(&self.host, &project.path, &["show-ref", "--verify", "--quiet", &format!("refs/heads/{}", attempt.branch)]).await?;
                if exists.code != Some(1) { return Err(blocked("The branch ownership receipt changed. Compensation left it untouched.")); }
            }
            Ok::<(), Failure>(())
        }.await;
        // Same order as before. The claim is released in projects-gate order,
        // after Git, and the attempt, project and thread are verified unchanged.
        let _action = sup.action.lock().await;
        let _projects = self.projects_gate.lock().await;
        drop(claim);
        let finished = removed.and_then(|()| {
            let mut current = self.project(project_id)?;
            current.revision = project.revision;
            if self.task_owned(project_id, id)? != attempt || current != project {
                return Err(blocked("The attempt or project changed during compensation. Resume compensation to continue."));
            }
            if self.task_compensation_thread(&attempt, project_id, &thread_id, &sup)? != thread_exists {
                return Err(blocked("The reserved thread identity changed. Compensation left it untouched."));
            }
            if thread_exists { self.core.decide(&thread_id, &[DecidedEvent::ThreadDeleted])?; }
            let owner = owner_path(&attempt);
            if owner.exists() && noli_platform::fs::read_to_string(&owner).map_err(Failure::workspace_io)? == id.as_str() { std::fs::remove_file(owner).map_err(Failure::workspace_io)?; }
            Ok(())
        });
        if let Err(error) = finished {
            self.task_record_blocked(project_id, attempt, &error)?;
            return Err(error);
        }
        self.task_commit(attempt, Phase::Compensated)
    }

    /// Whether the reserved thread exists. Refuses a changed identity or a used thread.
    fn task_compensation_thread(&self, attempt: &TaskAttempt, project_id: &str, thread_id: &ThreadId, sup: &Supervisor) -> Result<bool> {
        let thread_exists = match self.core.thread(thread_id) {
            Ok(thread) if thread.workspace.path == attempt.workspace_path && thread.workspace.branch.as_deref() == Some(attempt.branch.as_str())
                && thread.project_id.as_deref() == Some(project_id) => true,
            Ok(_) => return Err(blocked("The reserved thread identity changed. Compensation left it untouched.")),
            Err(noli_core::CoreError::UnknownThread(_)) => false,
            Err(error) => return Err(error.into()),
        };
        if (thread_exists && self.core.has_turns(thread_id)?) || sup.state.lock().live.process == ui::ProcessState::Live {
            return Err(blocked("The task thread has been used. Stop it explicitly; compensation cannot discard its work."));
        }
        Ok(thread_exists)
    }
}

// Unix only: FIFO and symbolic link fixtures.
#[cfg(all(test, unix))]
#[allow(clippy::unwrap_used, clippy::expect_used)]
#[path = "task_saga_tests.rs"]
mod tests;
