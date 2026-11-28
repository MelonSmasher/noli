//! CI downloads retain private files and expose only metadata with opaque tickets.
//! Log/report model reads need an exact-content grant in the native tool owner:
//! a person's dock answer, or Noli's own while the thread is in Yolo.
use noli_forge::{ForgeError, artifact_cache, ci_data, transport::{ForgeRequester, download::{self, ByteSelection}}};
use noli_ui_api::*;
use tokio_util::sync::CancellationToken;
use crate::runtime::{Failure, Result, Runtime};

fn cancelled(cancel: &CancellationToken) -> Result<()> {
    if cancel.is_cancelled() { Err(Failure::forge(ForgeError::Cancelled("CI data request cancelled.".into()))) } else { Ok(()) }
}

/// File creation, reads, fsync and unlink stay off the async request worker.
async fn storage_work<T: Send + 'static>(work: impl FnOnce() -> std::result::Result<T, ForgeError> + Send + 'static) -> Result<T> {
    tokio::task::spawn_blocking(work).await
        .map_err(|_| Failure::internal("forge_ci_storage", "Private CI storage work stopped."))?.map_err(Failure::forge)
}

async fn stage(cache: std::sync::Arc<artifact_cache::CiDataCache>, admission: std::sync::Arc<tokio::sync::OwnedSemaphorePermit>) -> Result<download::PrivateTempFile> {
    storage_work(move || cache.stage().map(|file| download::PrivateTempFile::from(file).with_admission(admission))).await
}
impl Runtime {
    pub async fn forge_ci_data_request(&self, owner: &ForgeReadOwner, request: ForgeCiDataRequest, cancel: &CancellationToken) -> Result<ForgeCiDataResponse> {
        let authority = self.forge_read_authority(owner).await?;
        let client = self.forge_accounts().client_for_repository(&authority.repository).await.map_err(Failure::forge)?;
        let context = client.cache_context(&authority.repository).await.map_err(Failure::forge)?;
        ci_data::validate_selection(&client, &context, &request.selection).map_err(Failure::forge)?;
        let selected = ci_data::selected_job(&client, &context, &request.selection, cancel).await.map_err(Failure::forge)?;
        self.ensure_forge_read_authority(owner, &authority).await?;
        client.ensure_current().await.map_err(Failure::forge)?;
        cancelled(cancel)?;
        let cache = self.ci_data_cache.clone();
        let admission = std::sync::Arc::new(cache.admit(cancel).await.map_err(Failure::forge)?);
        let mut staged = None;
        let junit = matches!(&request.action, ForgeCiDataAction::Junit { .. });
        let mut data = match request.action {
            ForgeCiDataAction::Log { .. } if selected.deleted => ForgeCiData::Log(ForgeCiLog {
                availability: ForgeCiAvailability::Deleted, text: String::new(), offset: 0, bytes: 0, total: None, truncated: false, redaction: ci_data::REDACTION.into(),
            }),
            ForgeCiDataAction::Log { window } => {
                let selection = match window {
                    ForgeCiLogWindow::Range { offset, length } => ByteSelection::Range { offset, length: length as usize },
                    ForgeCiLogWindow::Tail { length } => ByteSelection::Tail { length: length as usize },
                };
                let downloaded = download::fetch(&client, selected.log_path(client.origin().provider), selection, stage(cache.clone(), admission.clone()).await?, cancel).await.map_err(Failure::forge)?;
                let availability = ci_data::availability(&downloaded.receipt, &selected);
                let receipt = downloaded.receipt;
                let file = downloaded.file;
                let (file, text, display_truncated) = if matches!(receipt.status, 200 | 206) {
                    storage_work(move || {
                        let mut file = file;
                        let bytes = artifact_cache::read_log(file.as_file_mut())?;
                        let (text, truncated) = ci_data::display_text_bounded(&String::from_utf8_lossy(&bytes), download::LOG_WINDOW);
                        Ok((file, text, truncated))
                    }).await?
                } else { (file, String::new(), false) };
                if matches!(receipt.status, 200 | 206) { staged = Some(file); }
                ForgeCiData::Log(ForgeCiLog { availability, text, offset: receipt.offset, bytes: receipt.bytes, total: receipt.total, truncated: receipt.truncated || display_truncated, redaction: ci_data::REDACTION.into() })
            },
            ForgeCiDataAction::Artifacts => ForgeCiData::Artifacts(ci_data::artifacts(&client, &selected, cancel).await.map_err(Failure::forge)?),
            ForgeCiDataAction::Reports => ForgeCiData::Reports(ci_data::reports(&client, &selected, cancel).await.map_err(Failure::forge)?),
            ForgeCiDataAction::DownloadArtifact { artifact_id } | ForgeCiDataAction::Junit { artifact_id } => {
                let artifacts = ci_data::artifacts(&client, &selected, cancel).await.map_err(Failure::forge)?;
                let mut artifact = artifacts.items.into_iter().find(|item| item.id == artifact_id).ok_or_else(|| Failure::forge(ForgeError::NotFound("Artifact is not exposed by the selected native run or job.".into())))?;
                if matches!(artifact.availability, ForgeCiAvailability::Expired | ForgeCiAvailability::Deleted | ForgeCiAvailability::InProgress) {
                    if junit { ForgeCiData::Reports(ci_data::missing_reports("JUnit artifact", artifact.availability)) }
                    else { ForgeCiData::Artifact(ForgeCiStoredArtifact { artifact, ticket: None, entries: Vec::new(), expanded_bytes: 0, retained_until_ms: None }) }
                } else {
                    if artifact.bytes > download::ARCHIVE_BYTES as u64 { return Err(Failure::input("forge_ci_artifact_limit", "Artifact exceeds the 32 MiB compressed download limit.")); }
                    let path = selected.artifact_path(client.origin().provider, &artifact_id).map_err(Failure::forge)?;
                    let downloaded = download::fetch(&client, path, ByteSelection::Archive, stage(cache.clone(), admission.clone()).await?, cancel).await.map_err(Failure::forge)?;
                    artifact.availability = ci_data::availability(&downloaded.receipt, &selected);
                    if !matches!(downloaded.receipt.status, 200 | 206) {
                        if junit { ForgeCiData::Reports(ci_data::missing_reports("JUnit artifact", artifact.availability)) }
                        else { ForgeCiData::Artifact(ForgeCiStoredArtifact { artifact, ticket: None, entries: Vec::new(), expanded_bytes: 0, retained_until_ms: None }) }
                    } else {
                        let file = downloaded.file;
                        let inspection_admission = admission.clone();
                        let inspection_cancel = cancel.child_token();
                        let _guard = inspection_cancel.clone().drop_guard();
                        let inspected = tokio::task::spawn_blocking(move || {
                            let mut file = file.into_inner();
                            let inspected = artifact_cache::inspect_archive(file.as_file_mut(), junit, &inspection_cancel)?;
                            Ok::<_, ForgeError>((download::PrivateTempFile::from(file).with_admission(inspection_admission), inspected))
                        }).await.map_err(|_| Failure::internal("forge_ci_archive", "CI archive inspection stopped."))?.map_err(Failure::forge)?;
                        staged = Some(inspected.0);
                        let inspected = inspected.1;
                        if junit {
                            let complete = inspected.reports_complete && inspected.junit_files > 0;
                            let passed = if complete { ci_data::report_passed(&inspected.reports) } else { None };
                            ForgeCiData::Reports(ForgeCiReports { availability: if inspected.junit_files == 0 { ForgeCiAvailability::Missing } else { ForgeCiAvailability::Available },
                                source: format!("JUnit in {}. {}", artifact.name, artifact.scope), items: inspected.reports, complete, passed,
                                limitation: (!complete).then(|| "No complete bounded JUnit report was found. Missing data is not passing.".into()), redaction: ci_data::REDACTION.into() })
                        } else { ForgeCiData::Artifact(ForgeCiStoredArtifact { artifact, ticket: None, entries: inspected.entries, expanded_bytes: inspected.expanded_bytes, retained_until_ms: None }) }
                    }
                }
            },
        };
        // Refresh native relationship metadata after all byte/report I/O. This
        // rejects erased/replaced jobs and never converts a historical attempt.
        let after = ci_data::selected_job(&client, &context, &request.selection, cancel).await.map_err(Failure::forge)?;
        if after.deleted != selected.deleted { return Err(Failure::conflict("forge_ci_job_changed", "The selected job was erased during the request.")); }
        self.ensure_forge_read_authority(owner, &authority).await?;
        client.ensure_current().await.map_err(Failure::forge)?;
        if client.cache_context(&authority.repository).await.map_err(Failure::forge)? != context { return Err(Failure::conflict("forge_ci_context_changed", "The acting account or repository binding changed.")); }
        cancelled(cancel)?;
        if let Some(file) = staged {
            let install_cache = cache.clone(); let install_context = context.clone(); let install_selection = request.selection.clone();
            let (ticket, removed) = storage_work(move || install_cache.install(file.into_inner(), install_context, install_selection)).await?;
            if let ForgeCiData::Artifact(artifact) = &mut data {
                artifact.ticket = Some(ticket.clone());
                artifact.retained_until_ms = Some(ci_data::now_ms() + artifact_cache::RETENTION.as_millis() as i64);
            }
            let cleanup_cache = cache.clone(); let cleanup_context = context.clone(); let cleanup_selection = request.selection.clone();
            let cleanup_ticket = ticket.clone(); let cleanup_client = client.clone();
            tokio::spawn(async move {
                tokio::select! { _ = cleanup_client.revoked() => {}, _ = removed.cancelled() => {}, _ = tokio::time::sleep(artifact_cache::RETENTION) => {} }
                let _ = storage_work(move || { cleanup_cache.remove(&cleanup_ticket, &cleanup_context, &cleanup_selection); Ok(()) }).await;
            });
            // Close the install race too. Revocation removes the exact ticket;
            // neither data nor its handle can be returned under changed authority.
            let current = async {
                self.ensure_forge_read_authority(owner, &authority).await?;
                client.ensure_current().await.map_err(Failure::forge)?;
                cancelled(cancel)
            }.await;
            if let Err(error) = current {
                let cleanup_selection = request.selection.clone();
                let _ = storage_work(move || { cache.remove(&ticket, &context, &cleanup_selection); Ok(()) }).await;
                return Err(error);
            }
        }
        Ok(ForgeCiDataResponse { context, selection: request.selection, checked_ms: ci_data::now_ms(), data })
    }
}

#[cfg(test)]
#[path = "../../noli-forge/tests/ci_native.rs"]
mod provider_fixture;

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
    use super::*;
    use super::provider_fixture as provider;
    use noli_core::{Core, CommandId, DecidedEvent, ForgeRemoteBinding, ForgeRemoteDirection, ProjectId};
    use crate::{runtime::{RuntimeConfig, ServerIdentity}, secrets::FileStore};
    use std::{path::Path, time::Duration, sync::{Arc, atomic::Ordering}};

    #[tokio::test(flavor = "current_thread")]
    async fn private_ci_storage_work_keeps_the_async_worker_responsive() {
        let (entered, started) = tokio::sync::oneshot::channel();
        let (release, held) = std::sync::mpsc::channel();
        let start = std::time::Instant::now();
        let storage = tokio::spawn(storage_work(move || {
            let _ = entered.send(());
            // A deadline also releases the regression if work accidentally moves inline.
            held.recv_timeout(Duration::from_secs(2)).map_err(|_| ForgeError::Failed("gated storage timed out".into()))?;
            Ok(())
        }));
        started.await.unwrap();
        let responsive = start.elapsed() < Duration::from_secs(1);
        let _ = release.send(());
        let result = storage.await.unwrap();
        assert!(responsive, "a blocked filesystem job must not stall the sole async worker");
        result.unwrap();
    }

    async fn setup(root: &Path, fixture: &provider::Fixture) -> (Arc<Runtime>, ForgeReadOwner, ForgeCiDataSelection) {
        let runtime = Runtime::with_factory(Arc::new(Core::open(&root.join("state.sqlite")).unwrap()), RuntimeConfig {
            identity: ServerIdentity { server_id: "ci-data-183".into(), server_version: "private".into(), started_ms: 0 },
            data_dir: root.into(), host: noli_host::Host::local(), launcher: Arc::new(noli_adapter_omp::LocalLauncher::default()), omp_path: None,
            secrets: Arc::new(FileStore::new(root.join("secrets.json"))), live: Arc::new(|_, _| {}),
        }, Arc::new(|_| Arc::new(noli_adapter_fake::FakeAgent::new()))).unwrap();
        runtime.execute(UiCommand::Forge { request: ForgeAccountsRequest::ConfigureOrigin { origin: fixture.origin.clone(), ca_pem: Some(fixture.pem.clone()) } }).await.unwrap();
        let account = runtime.forge_accounts().connect_token(&fixture.origin.id, zeroize::Zeroizing::new(provider::TOKEN.into()), ForgeCredentialScope::ThisMachine, &CancellationToken::new()).await.unwrap();
        let repository = fixture.context().repository;
        let known = ForgeRepository { repository: repository.clone(), path: "group/repo".into(), web_url: format!("{}/group/repo", fixture.origin.web_base), default_branch: Some("main".into()), upstream: None, fetched_ms: 1 };
        runtime.core().put_forge_repository(&known, None, 1).unwrap();
        let project = ProjectId::new("ci-data-project");
        let mut identity = noli_forge::identity_from_url("origin", &format!("{}/group/repo.git", fixture.origin.web_base), &[fixture.origin.clone()]).unwrap();
        identity.stable = Some(repository.id.clone());
        runtime.core().apply(None, &CommandId::generate(), vec![
            DecidedEvent::ProjectAdded { project_id: project.clone(), name: "CI data qualification".into(), path: root.display().to_string(), is_git: true, default_branch: Some("main".into()) },
            DecidedEvent::ProjectRepositorySet { project_id: project.clone(), repository: Some(identity.clone()) },
        ], vec![]).unwrap();
        runtime.core().bind_forge_remote(&ForgeRemoteBinding { project_id: project, remote: "origin".into(), direction: ForgeRemoteDirection::Fetch, locator_key: identity.key, origin: repository.origin.clone(), stable: Some(repository.id.clone()) }).unwrap();
        runtime.forge_accounts().bind_repository(&repository, &account.id).unwrap();
        let owner = ForgeReadOwner::Repository { repository, account: account.id.clone() };
        let mut run = fixture.run_handle(); run.account = account.id;
        let github = fixture.origin.provider == ForgeKind::Github;
        let job_id = if github { "802" } else { "803" };
        let mut job = run.clone(); job.kind = ForgeResourceKind::Job;
        job.resource = if github { ForgeResourceId::Github { id: job_id.into(), node_id: None, number: None } } else { ForgeResourceId::Gitlab { id: job_id.into(), number: None } };
        job.web_url = format!("{}/group/repo/{}{job_id}", fixture.origin.web_base, if github { "actions/runs/501/job/" } else { "-/jobs/" });
        (runtime, owner, ForgeCiDataSelection { run, job, sha: provider::SHA.into(), attempt: github.then_some(2) })
    }
    fn stored_bytes(root: &Path) -> u64 {
        std::fs::read_dir(root).unwrap().filter_map(|entry| entry.ok()).filter(|entry| entry.file_name().to_string_lossy().starts_with("ci-private-"))
            .flat_map(|entry| std::fs::read_dir(entry.path()).unwrap()).filter_map(|entry| entry.ok()).map(|entry| entry.metadata().unwrap().len()).sum()
    }
    #[tokio::test]
    async fn runtime_native_bytes_reports_and_revocation_cleanup() -> provider::Result<()> {
        for forge in [ForgeKind::Github, ForgeKind::Gitlab] {
            let fixture = provider::Fixture::start(forge).await?; let directory = tempfile::tempdir()?;
            let (runtime, owner, selection) = setup(directory.path(), &fixture).await;
            let read = ForgeCiDataRequest { selection: selection.clone(), action: ForgeCiDataAction::Log { window: ForgeCiLogWindow::Tail { length: download::LOG_WINDOW as u32 } } };
            let UiCommandResult::ForgeCiData(result) = runtime.execute(UiCommand::ForgeCiData { owner: owner.clone(), request: read.clone() }).await? else { panic!("native CI data receipt"); };
            let ForgeCiData::Log(log) = result.data else { panic!("native log"); };
            assert_eq!(log.total, Some(provider::data::LOG_BYTES as u64)); assert_eq!(log.bytes, download::LOG_WINDOW as u64); assert!(log.truncated);
            assert!(stored_bytes(directory.path()) > 0);
            fixture.data.expired.store(true, Ordering::SeqCst);
            let expired = runtime.forge_ci_data_request(&owner, read.clone(), &CancellationToken::new()).await?;
            assert!(matches!(&expired.data, ForgeCiData::Log(ForgeCiLog { availability: ForgeCiAvailability::Expired, text, .. }) if text.is_empty()));
            fixture.data.expired.store(false, Ordering::SeqCst);
            let id = if forge == ForgeKind::Github { "601" } else { "803" };
            let artifact = runtime.forge_ci_data_request(&owner, ForgeCiDataRequest { selection: selection.clone(), action: ForgeCiDataAction::DownloadArtifact { artifact_id: id.into() } }, &CancellationToken::new()).await?;
            assert!(matches!(&artifact.data, ForgeCiData::Artifact(ForgeCiStoredArtifact { ticket: Some(_), entries, .. }) if entries.len() == 1));
            let reports = runtime.forge_ci_data_request(&owner, ForgeCiDataRequest { selection: selection.clone(), action: ForgeCiDataAction::Reports }, &CancellationToken::new()).await?;
            assert!(matches!(&reports.data, ForgeCiData::Reports(report) if report.items.iter().any(|item| item.outcome == ForgeCiReportOutcome::Failed)));
            let before = stored_bytes(directory.path());
            fixture.data.archive_mode.store(1, Ordering::SeqCst);
            assert!(runtime.forge_ci_data_request(&owner, ForgeCiDataRequest { selection, action: ForgeCiDataAction::DownloadArtifact { artifact_id: id.into() } }, &CancellationToken::new()).await.is_err());
            assert_eq!(stored_bytes(directory.path()), before, "Unsafe archive must not publish a file");
            let ForgeReadOwner::Repository { account, .. } = &owner else { unreachable!() };
            runtime.forge_accounts().logout(account).await?;
            tokio::time::timeout(Duration::from_secs(5), async { while stored_bytes(directory.path()) != 0 { tokio::time::sleep(Duration::from_millis(10)).await; } }).await?;
            assert!(runtime.forge_ci_data_request(&owner, read, &CancellationToken::new()).await.is_err());
            assert!(fixture.data.signed.lock().iter().all(|(auth, cookie)| !auth && !cookie));
            runtime.shutdown().await;
        }
        println!("CI_DATA_RUNTIME_NATIVE_REVOCATION_OK"); Ok(())
    }
    #[tokio::test]
    async fn runtime_selected_attempt_mismatch_never_downloads() -> provider::Result<()> {
        let fixture = provider::Fixture::start(ForgeKind::Github).await?; let directory = tempfile::tempdir()?;
        let (runtime, owner, mut selection) = setup(directory.path(), &fixture).await;
        selection.attempt = Some(1);
        let result = runtime.forge_ci_data_request(&owner, ForgeCiDataRequest { selection, action: ForgeCiDataAction::Log { window: ForgeCiLogWindow::Tail { length: 64 } } }, &CancellationToken::new()).await;
        assert!(result.is_err()); assert!(fixture.data.signed.lock().is_empty()); assert_eq!(stored_bytes(directory.path()), 0);
        runtime.shutdown().await; println!("CI_DATA_RUNTIME_ATTEMPT_FENCE_OK"); Ok(())
    }

    #[test]
    fn failed_final_ci_fences_and_aborted_requests_cleanup_staged_downloads() {
        let executor = tokio::runtime::Builder::new_current_thread().enable_all().max_blocking_threads(1).build().unwrap();
        executor.block_on(async {
            for case in ["attempt", "erased", "authority", "cancel", "abort"] {
                let forge = if case == "attempt" { ForgeKind::Github } else { ForgeKind::Gitlab };
                let fixture = provider::Fixture::start(forge).await.unwrap();
                let directory = tempfile::tempdir().unwrap();
                let (runtime, owner, selection) = setup(directory.path(), &fixture).await;
                let bytes = fixture.data.pause();
                let cancel = CancellationToken::new();
                let request_runtime = runtime.clone(); let request_cancel = cancel.clone();
                let request = tokio::spawn(async move {
                    request_runtime.forge_ci_data_request(&owner, ForgeCiDataRequest {
                        selection, action: ForgeCiDataAction::Log { window: ForgeCiLogWindow::Tail { length: 64 } },
                    }, &request_cancel).await
                });
                tokio::time::timeout(Duration::from_secs(5), bytes.entered.notified()).await.unwrap();
                let job_path = if forge == ForgeKind::Github { "/api/v3/repos/group/repo/actions/jobs/802" } else { "/api/v4/projects/71/jobs/803" };
                if case == "attempt" { fixture.replies.lock().get_mut(job_path).unwrap().body["run_attempt"] = serde_json::json!(1); }
                if case == "erased" { fixture.replies.lock().get_mut(job_path).unwrap().body["erased_at"] = serde_json::json!("2026-01-01T00:00:00Z"); }
                let final_job = fixture.pause(if forge == ForgeKind::Github { "/actions/jobs/802" } else { "/jobs/803" });
                bytes.release.notify_one();
                tokio::time::timeout(Duration::from_secs(5), final_job.entered.notified()).await.unwrap();
                // The final native refresh is reached only after bytes were staged and read.
                let root = directory.path().to_path_buf();
                let pending = tokio::task::spawn_blocking(move || {
                    std::fs::read_dir(root).unwrap().filter_map(|entry| entry.ok())
                        .filter(|entry| entry.file_name().to_string_lossy().starts_with("ci-private-"))
                        .flat_map(|entry| std::fs::read_dir(entry.path()).unwrap()).filter_map(|entry| entry.ok())
                        .filter(|entry| entry.file_name().to_string_lossy().starts_with("pending-"))
                        .map(|entry| entry.path()).collect::<Vec<_>>()
                }).await.unwrap();
                assert_eq!(pending.len(), 1);
                if case == "authority" {
                    let core = runtime.core().clone();
                    tokio::task::spawn_blocking(move || core.apply(None, &CommandId::generate(), vec![
                        DecidedEvent::ProjectRepositorySet { project_id: ProjectId::new("ci-data-project"), repository: None },
                    ], vec![])).await.unwrap().unwrap();
                }
                if case == "cancel" { cancel.cancel(); }
                if case == "abort" { request.abort(); }
                final_job.release.notify_one();
                let result = tokio::time::timeout(Duration::from_secs(2), request).await.unwrap();
                if case == "abort" { assert!(matches!(result, Err(error) if error.is_cancelled())); }
                else { assert!(result.unwrap().is_err(), "{case} must reject the staged download"); }
                tokio::time::timeout(Duration::from_secs(5), async {
                    while pending[0].exists() { tokio::time::sleep(Duration::from_millis(5)).await; }
                }).await.unwrap();
                assert_eq!(stored_bytes(directory.path()), 0);
                runtime.shutdown().await;
            }
        });
    }
    #[tokio::test]
    async fn ci_discovery_and_download_keep_content_private_for_both_forges() -> provider::Result<()> {
        for forge in [ForgeKind::Github, ForgeKind::Gitlab] {
            let fixture = provider::Fixture::start(forge).await?;
            provider::actions::enable(&fixture);
            let directory = tempfile::tempdir()?;
            let (runtime, owner, selection) = setup(directory.path(), &fixture).await;
            let cancel = CancellationToken::new();
            let options = runtime.forge_ci_action_options_request(&owner, ForgeCiActionsRequest::Inspect {
                selection: ForgeCiSelection { git_ref: Some("topic".into()), sha: Some(provider::SHA.into()), ..Default::default() },
                workflow_id: (forge == ForgeKind::Github).then(|| "42".into()),
            }, &cancel).await?;
            assert_eq!(options.target.kind, ForgeResourceKind::Repository);
            assert_eq!(options.policy, ForgeCiInputPolicy::default());
            if forge == ForgeKind::Github {
                assert_eq!(options.workflows[0].id, "42");
                let declaration = options.workflow.unwrap();
                assert_eq!(declaration.sha, provider::SHA);
                assert_eq!(declaration.inputs[0].name, "mode");
                assert!(declaration.inputs[0].permitted_values.is_empty(), "provider choices do not grant input permission");
            }
            let artifact_id = if forge == ForgeKind::Github { "601" } else { "803" };
            let result = runtime.forge_ci_data_request(&owner, ForgeCiDataRequest {
                selection: selection.clone(), action: ForgeCiDataAction::DownloadArtifact { artifact_id: artifact_id.into() },
            }, &cancel).await?;
            let encoded = serde_json::to_string(&result)?;
            for private in ["failure detail", "testcase", "ci-signed", "signed=", "ci-log-secret-canary", "ci-private-"] {
                assert!(!encoded.contains(private), "download metadata must not expose {private}");
            }
            let ForgeCiData::Artifact(stored) = result.data else { panic!("stored metadata"); };
            assert!(stored.ticket.is_some());
            assert_eq!(stored.entries.len(), 1);
            assert_eq!(stored.entries[0].name, "reports/junit.xml");
            fixture.data.expired.store(true, Ordering::SeqCst);
            let expired = runtime.forge_ci_data_request(&owner, ForgeCiDataRequest {
                selection, action: ForgeCiDataAction::DownloadArtifact { artifact_id: artifact_id.into() },
            }, &cancel).await?;
            assert!(matches!(expired.data, ForgeCiData::Artifact(ForgeCiStoredArtifact {
                ticket: None, artifact: ForgeCiArtifact { availability: ForgeCiAvailability::Expired, .. }, ..
            })));
            assert_eq!(fixture.actions.effects.load(Ordering::SeqCst), 0, "discovery/download must never dispatch writes");
            runtime.shutdown().await;
        }
        Ok(())
    }
}
