use std::{io::{self, Read}, path::Path, sync::{Arc, atomic::{AtomicBool, Ordering::SeqCst}}, time::Duration};

use noli_client::Pool;
use noli_update_manifest::{check_package, verify_payload};
use tauri::{AppHandle, Manager};
use tauri_plugin_dialog::DialogExt;
use tauri_plugin_updater::{Update, UpdaterExt};
use tokio::{io::AsyncWriteExt, sync::watch};

use super::{Config, OperationPhase, Stage, Updater, channel::{self, FileIdentity, Install, Package, Probe}, discovery::{self, Discovery, Offer}, journal::{Attempt, Journal, Locked, Phase, Stage as Staged}};
use crate::{DraftCancellation, Shutdown, ShutdownIntent, cancel_drafts, exit_after_stop, flush_drafts, stop_services};

pub(super) struct InstallError {
    pub stage: Stage,
    pub message: String,
    pub unresolved: bool,
    pub recovery: Option<Box<Attempt>>,
}

impl InstallError {
    fn new(stage: Stage, message: impl ToString) -> Self {
        Self { stage, message: message.to_string(), unresolved: false, recovery: None }
    }

    fn unresolved(mut self, recovery: Option<Attempt>) -> Self {
        self.unresolved = true;
        self.recovery = recovery.map(Box::new);
        self
    }

    fn join(stage: Stage, err: tauri::Error) -> Self {
        Self::new(stage, format!("Desktop update worker failed: {err}"))
    }
}

pub(super) fn spawn(handle: AppHandle, id: uuid::Uuid, config: Arc<Config>, offer: Arc<Offer>, install: Install, cancel: watch::Receiver<()>) {
    tauri::async_runtime::spawn(async move {
        if let Err(err) = run(&handle, id, &config, offer, install, cancel).await {
            handle.state::<Updater>().fail(&handle, id, err);
        }
    });
}

pub(super) async fn download(discovery: &Discovery, url: &str, size: u64, staged: &super::journal::Stage, mut progress: impl FnMut(u64)) -> Result<(), InstallError> {
    let mut response = discovery.get(url, size, Duration::from_secs(15 * 60)).await
        .map_err(|error| InstallError::new(Stage::Download, error.message))?;
    let mut file = tokio::fs::OpenOptions::from(noli_platform::fs::open_options()).write(true).open(&staged.path).await
        .map_err(|err| InstallError::new(Stage::Download, err))?;
    let mut bytes = 0;
    let mut last = tokio::time::Instant::now();
    while let Some(chunk) = discovery::read_chunk(&mut response).await.map_err(|error| InstallError::new(Stage::Download, error.message))? {
        let chunk = chunk.as_ref();
        bytes += chunk.len() as u64;
        discovery::check_limit(bytes, size).map_err(|error| InstallError::new(Stage::Verify, error.message))?;
        file.write_all(chunk).await.map_err(|err| InstallError::new(Stage::Download, err))?;
        if last.elapsed() >= Duration::from_millis(200) {
            progress(bytes);
            last = tokio::time::Instant::now();
        }
    }
    file.flush().await.map_err(|err| InstallError::new(Stage::Download, err))?;
    if bytes != size { return Err(InstallError::new(Stage::Verify, format!("The update download was {bytes} bytes; expected {size}."))); }
    Ok(())
}

/// `stopped` records that the Windows installer hook already stopped Noli's services.
fn verify(handle: &AppHandle, offer: &Offer, install: &Install, staged: &super::journal::Stage, public_key: &str, stopped: &Arc<AtomicBool>) -> Result<(Update, Vec<u8>), InstallError> {
    let fail = |message: &dyn std::fmt::Display| InstallError::new(Stage::Verify, message);
    let payload = offer.payload.as_ref().ok_or_else(|| fail(&"The offer has no executable payload."))?;
    let manifest_url = offer.manifest_url.as_ref().ok_or_else(|| fail(&"The offer has no update manifest."))?;
    let mut bytes = Vec::with_capacity(usize::try_from(payload.platform.size).map_err(|err| fail(&err))?);
    noli_platform::fs::open(&staged.path).and_then(|file| file.take(payload.platform.size + 1).read_to_end(&mut bytes)).map_err(|err| fail(&err))?;
    verify_download(&bytes, payload, &offer.version, public_key)?;
    // restore_update never does networking. Tauri rejects a non-HTTPS endpoint
    // on release builds even though it won't be used. For a qualification
    // feed use its tag's canonical HTTPS manifest as this inert parameter.
    let manifest_endpoint = reqwest::Url::parse(manifest_url).map_err(|err| fail(&err))?;
    let endpoint = if cfg!(feature = "qualification") && manifest_endpoint.scheme() == "http" {
        reqwest::Url::parse(&noli_update_manifest::Feed::official().asset_url(&offer.view.tag, noli_update_manifest::MANIFEST_ASSET)).map_err(|err| fail(&err))?
    } else { manifest_endpoint };
    // Windows only: the plugin starts the NSIS installer and exits at once, so
    // finish what quitting would do first. The drafts and the bundled server
    // are already saved and drained. Runs on a blocking worker, never a task.
    let (exiting, hooked) = (handle.clone(), Arc::clone(stopped));
    let update = handle.updater_builder().target(payload.target.key()).executable_path(&install.executable).pubkey(public_key)
        .on_before_exit(move || {
            hooked.store(true, SeqCst);
            tauri::async_runtime::block_on(stop_services(&exiting));
            exiting.state::<Shutdown>().stopped.store(true, SeqCst);
        })
        .endpoints(vec![endpoint]).and_then(|builder| builder.build())
        .and_then(|updater| updater.restore_update(payload.raw_manifest.clone()))
        .map_err(|err| fail(&err))?.ok_or_else(|| fail(&"The signed update is not newer than this build."))?;
    update.verify(&bytes).map_err(|err| fail(&err))?;
    Ok((update, bytes))
}

pub(super) fn verify_download(bytes: &[u8], payload: &noli_update_manifest::VerifiedOffer, version: &semver::Version, key: &str) -> Result<(), InstallError> {
    verify_payload(bytes, &payload.platform, version, key).map_err(|err| InstallError::new(Stage::Verify, err))?;
    check_package(&bytes[..bytes.len().min(64)], payload.target).map_err(|err| InstallError::new(Stage::Verify, err))
}

struct Staging { id: uuid::Uuid, journal: Journal, identity: Option<FileIdentity>, stopped: Arc<AtomicBool> }

async fn stage(handle: &AppHandle, feed: &Discovery, offer: Arc<Offer>, install: Install, staging: Staging) -> Result<(Staged, (Update, Vec<u8>)), InstallError> {
    let Staging { id, journal, identity, stopped } = staging;
    let executable = install.executable.clone();
    // This install-scoped file lock is also the staging liveness marker:
    // startup sweeping must not race a download or its verification worker.
    let staged = tauri::async_runtime::spawn_blocking(move || {
        check_image_identity(&executable, identity)?;
        let lock = journal.lock().map_err(|err| InstallError::new(Stage::Install, if err.kind() == io::ErrorKind::WouldBlock { "Another Noli process owns this installation's update. Wait for it to finish and try again.".into() } else { err.to_string() }))?;
        if let Some(attempt) = lock.read().map_err(|err| InstallError::new(Stage::Install, err).unresolved(None))? {
            let show = attempt.phase.is_recovery().then_some(attempt);
            return Err(InstallError::new(Stage::Install, "A previous desktop update must be reconciled first. Reopen Noli to review the update.").unresolved(show));
        }
        lock.stage().map_err(|err| InstallError::new(Stage::Download, err))
    }).await.map_err(|err| InstallError::join(Stage::Download, err))??;
    let payload = offer.payload.as_ref().ok_or_else(|| InstallError::new(Stage::Verify, "The offer has no executable payload."))?;
    let size = payload.platform.size;
    let updater = handle.state::<Updater>();
    download(feed, &payload.platform.url, size, &staged, |bytes| updater.progress(handle, id, OperationPhase::Downloading, bytes)).await?;
    updater.progress(handle, id, OperationPhase::Verifying, size);
    let handle = handle.clone();
    let key = feed.public_key.clone();
    tauri::async_runtime::spawn_blocking(move || {
        let verified = verify(&handle, &offer, &install, &staged, &key, &stopped)?;
        Ok((staged, verified))
    }).await
        .map_err(|err| InstallError::join(Stage::Verify, err))?
}

async fn run(handle: &AppHandle, id: uuid::Uuid, config: &Config, offer: Arc<Offer>, install: Install, mut cancel: watch::Receiver<()>) -> Result<(), InstallError> {
    let updater = handle.state::<Updater>();
    let journal = config.journal.clone().ok_or_else(|| InstallError::new(Stage::Install, "No recognized install path."))?;
    let feed = config.discovery.as_ref().map_err(|error| InstallError::new(Stage::Download, &error.message))?;
    let identity = config.image_identity;
    let stopped = Arc::new(AtomicBool::new(false));
    let staging = stage(handle, feed, Arc::clone(&offer), install.clone(), Staging { id, journal, identity, stopped: Arc::clone(&stopped) });
    let (staged, verified) = tokio::select! {
        biased;
        _ = cancel.changed() => return Ok(()),
        result = staging => result?,
    };
    let state = handle.state::<Shutdown>();
    let (request, receiver) = {
        let mut current = updater.state.lock();
        if current.active.as_ref().is_none_or(|active| active.id != id) { return Ok(()); }
        let Some(request) = state.begin(ShutdownIntent::Update).map_err(|err| InstallError::new(Stage::Drafts, err))? else {
            return Err(InstallError::new(Stage::Drafts, "Noli already started quitting. Try installing again if it stays open."));
        };
        if let Some(op) = current.view.operation.as_mut() { op.phase = OperationPhase::SavingDrafts; }
        current.publish(handle);
        request
    };
    let pool = handle.state::<Arc<Pool>>();
    if !flush_drafts(handle, &request, ShutdownIntent::Update, receiver).await {
        cancel_drafts(handle, &request, DraftCancellation::Drafts);
        return Err(InstallError::new(Stage::Drafts, "Drafts or attachments could not be saved. Noli stayed open; fix draft storage before trying again."));
    }
    pool.fence_owned_local_for_update();
    let total = verified.1.len() as u64;
    updater.progress(handle, id, OperationPhase::Installing, total);
    let result = handoff(handle, staged, id, offer, verified, install.clone(), (&config.probe, identity)).await;
    let (lock, mut attempt) = match result {
        Ok(result) => result,
        // The Windows hook stopped every service, then the installer failed
        // to start: this process can't resume. The previous install is intact.
        Err(error) if stopped.load(SeqCst) => {
            let explanation = format!("{} Noli closed to install the update but the installer did not start. Open Noli again to retry.", error.message);
            updater.fail(handle, id, InstallError::new(Stage::Install, &explanation));
            let on_close = handle.clone();
            handle.dialog().message(explanation).title("Noli could not update").show(move |_| exit_after_stop(&on_close));
            return Ok(());
        }
        Err(error) => {
            pool.resume_owned_local_after_update();
            cancel_drafts(handle, &request, DraftCancellation::Update);
            return Err(error);
        }
    };
    updater.progress(handle, id, OperationPhase::Restarting, total);
    stop_services(handle).await;
    if state.quit_after(&request) {
        exit_after_stop(handle);
        return Ok(());
    }
    let relaunch = tauri::async_runtime::spawn_blocking(move || {
        // The durable attempt now fences other installers. Drop the process
        // lock before spawning so the new build can reconcile immediately.
        drop(lock);
        relaunch(&install)
    }).await.map_err(|err| err.to_string()).and_then(|result| result);
    if let Err(message) = relaunch {
        let explanation = format!("Noli installed the update but could not reopen it: {message}. Open Noli again to continue.");
        attempt.phase = Phase::RelaunchFailed;
        attempt.message = Some(explanation.clone());
        attempt.updated_ms = discovery::now_ms();
        let write = attempt.clone();
        if let Some(journal) = config.journal.clone() && let Ok(Err(err)) = tauri::async_runtime::spawn_blocking(move || {
            let lock = journal.lock_existing()?;
            if lock.read()?.is_some_and(|current| current.id == write.id && current.phase == Phase::Handoff) { lock.write(&write)?; }
            Ok::<_, io::Error>(())
        }).await { tracing::warn!(%err, "Could not persist desktop relaunch failure"); }
        updater.fail(handle, id, InstallError::new(Stage::Relaunch, &explanation).unresolved(Some(attempt)));
        let handle = handle.clone();
        let on_close = handle.clone();
        handle.dialog().message(explanation).title("Noli updated — open it again").show(move |_| exit_after_stop(&on_close));
        return Ok(());
    }
    exit_after_stop(handle);
    Ok(())
}

fn relaunch(install: &Install) -> Result<(), String> {
    let mut command = std::process::Command::new(&install.executable);
    if install.package == Package::AppImage {
        noli_client::appimage::clean_environment(&mut command);
        command.env_remove("APPIMAGE").env_remove("APPDIR").env_remove("ARGV0").env_remove("OWD");
        if let Some(dir) = std::env::var_os("OWD").map(std::path::PathBuf::from).filter(|p| p.is_absolute() && p.is_dir()) {
            command.current_dir(dir);
        } else if let Some(dir) = install.root.parent() {
            command.current_dir(dir);
        }
    }
    // A macOS bundle was swapped in place: the same executable path now holds
    // the new build. The Windows installer relaunches Noli itself.
    command.spawn().map(|_| ()).map_err(|err| err.to_string())
}

async fn handoff(handle: &AppHandle, staged: Staged, id: uuid::Uuid, offer: Arc<Offer>, (update, bytes): (Update, Vec<u8>), install: Install, (probe, identity): (&Probe, Option<FileIdentity>)) -> Result<(Locked, Attempt), InstallError> {
    let from = handle.package_info().version.to_string();
    let probe = probe.clone();
    let (package, executable) = (install.package, install.executable.clone());
    let (lock, attempt) = tauri::async_runtime::spawn_blocking(move || {
        if channel::detect(&probe).channel.install() != Some(&install) {
            return Err(InstallError::new(Stage::Install, "Noli's install location changed. Reopen Noli and check again."));
        }
        let lock = staged.close().map_err(|err| InstallError::new(Stage::Install, err))?;
        check_image_identity(&install.executable, identity)?;
        let attempt = lock.start(id, offer.view.id.clone(), from, offer.view.version.clone())
            .map_err(|err| InstallError::new(Stage::Install, format!("Could not save the update handoff and backup: {err}")).unresolved(None))?;
        Ok((lock, attempt))
    }).await.map_err(|err| InstallError::join(Stage::Install, err))??;
    let drained = handle.state::<Arc<Pool>>().drain_owned_local_for_update().await;
    tauri::async_runtime::spawn_blocking(move || {
        if let Err(err) = drained {
            let intact = check_image_identity(&executable, identity).is_ok();
            return Err(fail_handoff(lock, attempt, InstallError::new(Stage::Install, err), intact));
        }
        if let Err(error) = check_image_identity(&executable, identity) {
            return Err(fail_handoff(lock, attempt, error, false));
        }
        if let Err(err) = update.install(bytes) {
            // In a rare failed rollback (e.g. storage disappears), do not
            // discard the only backup or allow a second installer.
            let restored = match package {
                Package::AppImage => files_match(&attempt.install_path, &attempt.backup_path).unwrap_or(false),
                // The bundle swap is atomic; the plugin reports when it could not put the previous app back.
                Package::MacApp => !matches!(err, tauri_plugin_updater::Error::PreviousAppNotRestored(_)) && check_image_identity(&executable, identity).is_ok(),
                // The installer never started.
                Package::Nsis => check_image_identity(&executable, identity).is_ok(),
            };
            return Err(fail_handoff(lock, attempt, InstallError::new(Stage::Install, err), restored));
        }
        let persisted = noli_platform::fs::open(&attempt.install_path).and_then(|file| file.sync_all()).and_then(|()| {
            attempt.install_path.parent().map_or(Ok(()), super::journal::sync_dir)
        });
        if let Err(err) = persisted {
            return Err(fail_handoff(lock, attempt, InstallError::new(Stage::Install, format!("Could not make the replacement durable: {err}")), false));
        }
        Ok((lock, attempt))
    }).await.map_err(|err| InstallError::join(Stage::Install, err).unresolved(None))?
}

fn check_image_identity(executable: &Path, expected: Option<FileIdentity>) -> Result<(), InstallError> {
    if expected.is_none() || channel::file_identity(executable) != expected {
        return Err(InstallError::new(Stage::Install, "Noli was replaced while it was open. Reopen it and check for updates again."));
    }
    Ok(())
}

fn fail_handoff(lock: Locked, mut attempt: Attempt, error: InstallError, restored: bool) -> InstallError {
    // Once the original image is verified intact, there is nothing to recover.
    // A failed rollback can still need the backup while the old app is open.
    if restored && lock.complete(&attempt, true).is_ok() { return error; }
    attempt.phase = Phase::Interrupted;
    attempt.updated_ms = discovery::now_ms();
    attempt.message = Some(format!("{}. The update could not cleanly release its handoff. Keep the backup and review recovery before retrying.", error.message));
    if let Err(err) = lock.write(&attempt) { tracing::warn!(%err, "Could not persist desktop recovery"); }
    error.unresolved(Some(attempt))
}

fn files_match(a: &Path, b: &Path) -> io::Result<bool> {
    use std::io::BufRead;
    let mut a = io::BufReader::new(noli_platform::fs::open(a)?);
    let mut b = io::BufReader::new(noli_platform::fs::open(b)?);
    loop {
        let (left, right) = (a.fill_buf()?, b.fill_buf()?);
        if left.is_empty() || right.is_empty() { return Ok(left.is_empty() && right.is_empty()); }
        let len = left.len().min(right.len());
        if left[..len] != right[..len] { return Ok(false); }
        a.consume(len);
        b.consume(len);
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;

    #[cfg(target_os = "linux")]
    #[test]
    fn admitted_image_identity_rejects_in_place_mutation_and_replacement() {
        let data = tempfile::tempdir().unwrap();
        let install = data.path().join("Noli.AppImage");
        std::fs::write(&install, b"old executable").unwrap();
        let admitted = channel::file_identity(&install);
        assert!(check_image_identity(&install, admitted).is_ok());
        std::fs::write(&install, b"mutated executable").unwrap();
        assert!(check_image_identity(&install, admitted).is_err());
        let admitted = channel::file_identity(&install);
        let replacement = data.path().join("replacement");
        std::fs::write(&replacement, b"mutated executable").unwrap();
        std::fs::rename(replacement, &install).unwrap();
        assert!(check_image_identity(&install, admitted).is_err());
    }

    #[test]
    fn post_drain_installer_failure_is_retryable_only_when_the_previous_image_is_intact() {
        let data = tempfile::tempdir().unwrap();
        let install = data.path().join("Noli.AppImage");
        std::fs::write(&install, b"old executable").unwrap();
        let journal = Journal::new(&Install::appimage(install.clone()), None).unwrap();
        for restored in [true, false] {
            let lock = journal.lock().unwrap();
            let attempt = lock.start(uuid::Uuid::now_v7(), "offer".into(), "1.0.0".into(), "1.1.0".into()).unwrap();
            if !restored {
                std::fs::remove_file(&install).unwrap();
                std::fs::write(&install, b"partial replacement").unwrap();
            }
            let intact = files_match(&install, &attempt.backup_path).unwrap();
            assert_eq!(intact, restored);
            let error = fail_handoff(lock, attempt.clone(), InstallError::new(Stage::Install, "Replacement failed"), intact);
            assert_eq!(error.unresolved, !restored);
            assert_eq!(journal.read().unwrap().map(|attempt| attempt.phase), (!restored).then_some(Phase::Interrupted));
            if !restored {
                assert_eq!(std::fs::read(&attempt.backup_path).unwrap(), b"old executable");
                assert_eq!(std::fs::read(&install).unwrap(), b"partial replacement");
                assert!(error.recovery.unwrap().message.unwrap().contains("review recovery"));
            } else {
                assert!(!attempt.backup_path.exists());
                #[cfg(unix)]
                assert_eq!(data.path().read_dir().unwrap().count(), 1);
            }
        }
    }
}
