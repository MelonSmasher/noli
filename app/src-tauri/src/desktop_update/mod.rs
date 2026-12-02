mod channel;
mod discovery;
mod install;
mod journal;

use std::{path::PathBuf, sync::Arc, sync::atomic::Ordering::SeqCst, time::Duration};

use noli_client::{ConnectionState, MachineView, THIS_DEVICE};
use noli_ui_api::ErrorClass;
use noli_update_manifest::Target;
use parking_lot::Mutex;
use semver::Version;
use serde::Serialize;
use tauri::{AppHandle, Emitter, Manager};
use tauri_plugin_dialog::DialogExt;
use tokio::sync::{Notify, watch};

use self::{channel::InstallChannel, discovery::{Discovery, Offer, now_ms}, journal::{Attempt, Journal, Phase}};
use super::{Result, Shutdown, error};

const EVENT: &str = "noli://desktop-update";
const HEALTH_TIMEOUT: Duration = Duration::from_secs(180);

#[derive(Clone, Serialize)]
pub(crate) struct DesktopUpdateView {
    current_version: String,
    install: InstallChannel,
    checking: bool,
    checked_ms: Option<i64>,
    check_error: Option<CheckError>,
    offer: Option<OfferView>,
    operation: Option<Operation>,
    failure: Option<Failure>,
    recovery: Option<Recovery>,
    completed: Option<Completed>,
}

#[derive(Clone, Serialize)]
struct CheckError { message: String, retry_at_ms: Option<i64> }

#[derive(Clone, Serialize)]
struct OfferView {
    id: String, version: String, tag: String, release_url: String, published_ms: Option<i64>, self_install: bool,
}

#[derive(Clone, Serialize)]
struct Operation {
    offer_id: String, version: String, phase: OperationPhase, downloaded_bytes: u64, total_bytes: Option<u64>,
}

#[derive(Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
enum OperationPhase { Downloading, Verifying, SavingDrafts, Installing, Restarting, Confirming }

#[derive(Clone, Serialize)]
struct Failure { offer_id: Option<String>, version: Option<String>, stage: Stage, message: String, retryable: bool }

#[derive(Clone, Copy, Serialize)]
#[serde(rename_all = "snake_case")]
enum Stage { Download, Verify, Drafts, Install, Relaunch }

#[derive(Clone, Serialize)]
struct Recovery {
    attempt_id: uuid::Uuid, from_version: String, to_version: String, state: Phase,
    message: String, backup_path: PathBuf, docs_url: &'static str,
}

#[derive(Clone, Serialize)]
struct Completed { from_version: String, version: String }

struct State {
    view: DesktopUpdateView,
    offer: Option<Arc<Offer>>,
    config: Option<Arc<Config>>,
    unresolved: bool,
    resolving: bool,
    active: Option<Active>,
}

type Admission = (Arc<Offer>, watch::Receiver<()>);

struct Active { id: uuid::Uuid, cancel: watch::Sender<()> }

struct Config {
    discovery: std::result::Result<Discovery, discovery::FetchError>,
    target: Option<Target>,
    journal: Option<Journal>,
    image_identity: Option<channel::FileIdentity>,
}

#[derive(PartialEq, Eq)]
enum Health { Pending, Connected(String), Failed(String) }

pub(crate) struct Updater {
    version: Version,
    state: Mutex<State>,
    check: Notify,
    stop: watch::Sender<bool>,
    health: watch::Sender<Health>,
}

impl State {
    // Emitting in this short in-memory section keeps events in transition
    // order even when progress and discovery are published by different tasks.
    fn publish(&self, handle: &AppHandle) {
        let _ = handle.emit_to("main", EVENT, &self.view);
    }

    fn request_check(&mut self, stopping: bool) -> Result<bool> {
        if self.config.is_none() || stopping {
            return Err(error(ErrorClass::Unavailable, "desktop_update.check_unavailable", "Desktop update checks are not available right now. Try again after Noli starts, or reopen Noli."));
        }
        Ok(!std::mem::replace(&mut self.view.checking, true))
    }

    fn admit(&mut self, offer_id: &str, stopping: bool) -> Result<Option<Admission>> {
        if self.active.is_some() && self.view.operation.as_ref().is_some_and(|operation| operation.offer_id == offer_id) {
            return Ok(None);
        }
        let offer = self.offer.as_ref().filter(|offer| offer.view.id == offer_id).ok_or_else(|| {
            error(ErrorClass::Conflict, "desktop_update.offer_changed", "The desktop update offer changed. Select the current offer and try again.")
        })?;
        if stopping {
            return Err(error(ErrorClass::Conflict, "desktop_update.busy", "Noli is closing."));
        }
        if self.active.is_some() {
            return Err(error(ErrorClass::Conflict, "desktop_update.busy", "Another desktop update is in progress."));
        }
        if self.unresolved {
            return Err(error(ErrorClass::Conflict, "desktop_update.unresolved_attempt", "A previous desktop update has not been reconciled. Review its recovery details first."));
        }
        if !offer.view.self_install {
            return Err(error(ErrorClass::Unavailable, "desktop_update.unavailable", "This desktop update must be installed manually."));
        }
        let (cancel, receiver) = watch::channel(());
        let id = uuid::Uuid::now_v7();
        self.active = Some(Active { id, cancel });
        self.view.failure = None;
        self.view.operation = Some(Operation {
            offer_id: offer_id.into(), version: offer.view.version.clone(), phase: OperationPhase::Downloading,
            downloaded_bytes: 0, total_bytes: offer.payload.as_ref().map(|payload| payload.platform.size),
        });
        Ok(Some((Arc::clone(offer), receiver)))
    }

    fn cancel_staging(&mut self) -> bool {
        if self.view.operation.as_ref().is_some_and(|op| matches!(op.phase, OperationPhase::Downloading | OperationPhase::Verifying))
            && let Some(active) = self.active.take()
        {
            active.cancel.send_replace(());
            self.view.operation = None;
            return true;
        }
        false
    }
}

impl Updater {
    pub fn new(version: Version) -> Self {
        let view = DesktopUpdateView {
            current_version: version.to_string(),
            install: InstallChannel::Link { reason: "Noli is determining how this build was installed." },
            checking: false, checked_ms: None, check_error: None, offer: None, operation: None,
            failure: None, recovery: None, completed: None,
        };
        Self { version, state: Mutex::new(State { view, offer: None, config: None, unresolved: true, resolving: false, active: None }),
            check: Notify::new(), stop: watch::channel(false).0, health: watch::channel(Health::Pending).0 }
    }

    pub fn stop(&self) { self.stop.send_replace(true); }

    pub fn cancel_staging(&self, handle: &AppHandle) {
        let mut state = self.state.lock();
        if state.cancel_staging() { state.publish(handle); }
    }

    fn progress(&self, handle: &AppHandle, id: uuid::Uuid, phase: OperationPhase, downloaded: u64) {
        let mut state = self.state.lock();
        if state.active.as_ref().is_some_and(|active| active.id == id) && let Some(op) = state.view.operation.as_mut() {
            op.phase = phase;
            op.downloaded_bytes = downloaded;
            state.publish(handle);
        }
    }

    fn fail(&self, handle: &AppHandle, id: uuid::Uuid, failed: install::InstallError) {
        let mut state = self.state.lock();
        if state.active.as_ref().is_none_or(|active| active.id != id) { return; }
        state.active = None;
        let op = state.view.operation.take();
        if failed.unresolved { state.unresolved = true; }
        if let Some(attempt) = failed.recovery { state.view.recovery = Some(recovery_view(&attempt)); }
        state.view.failure = Some(Failure {
            offer_id: op.as_ref().map(|op| op.offer_id.clone()), version: op.map(|op| op.version), stage: failed.stage,
            message: failed.message, retryable: !failed.unresolved,
        });
        state.publish(handle);
    }
}

pub(crate) fn observe_machines(handle: &AppHandle, machines: &[MachineView]) {
    let Some(updater) = handle.try_state::<Updater>() else { return; };
    let local = machines.iter().find(|machine| machine.machine.id == THIS_DEVICE);
    updater.health.send_if_modified(|current| {
        let next = match (local.map(|machine| &machine.state), &*current) {
            (Some(ConnectionState::Connected { server, .. }), Health::Connected(version)) if version == &server.server_version => return false,
            (Some(ConnectionState::Connected { server, .. }), _) => Health::Connected(server.server_version.clone()),
            (Some(ConnectionState::Failed { reason, .. }), Health::Failed(previous)) if previous == reason => return false,
            (Some(ConnectionState::Failed { reason, .. }), _) => Health::Failed(reason.clone()),
            (_, Health::Pending) => return false,
            _ => Health::Pending,
        };
        *current = next;
        true
    });
}

pub(crate) fn start(handle: AppHandle) {
    tauri::async_runtime::spawn(async move {
        let updater = handle.state::<Updater>();
        let appimage = outer_appimage(&handle);
        let current = updater.version.clone();
        let prepared = tauri::async_runtime::spawn_blocking(move || {
            let (target, channel) = channel::detect(tauri::utils::platform::bundle_type(), appimage.as_deref());
            let journal = if let Some(path) = channel.install_path() { Journal::new(path) }
                else { appimage.as_deref().and_then(channel::canonical_location).as_deref().and_then(Journal::new) };
            if let Some(journal) = &journal && let Err(err) = journal.clean_staging() {
                tracing::debug!(%err, "Could not sweep desktop update staging");
            }
            let image_identity = channel.install_path().and_then(channel::file_identity);
            (Arc::new(Config { discovery: Discovery::configured(&current), target, journal, image_identity }), channel)
        }).await;
        let Ok((config, channel)) = prepared else { return; };
        {
            let mut state = updater.state.lock();
            state.view.install = channel.clone();
            state.config = Some(config.clone());
            state.publish(&handle);
        }
        let ready = handle.state::<Shutdown>().ready.subscribe();
        let publish = |state: &State| state.publish(&handle);
        tokio::join!(
            reconcile(&updater, config.journal.clone(), ready, HEALTH_TIMEOUT, &publish),
            schedule(&handle, &updater, &config, &channel),
        );
    });
}

async fn wait_for_check(check: &Notify, stop: &mut watch::Receiver<bool>, due: tokio::time::Instant) -> bool {
    tokio::select! {
        biased;
        _ = stop.changed() => false,
        () = check.notified() => true,
        () = tokio::time::sleep_until(due) => true,
    }
}

async fn schedule(handle: &AppHandle, updater: &Updater, config: &Config, channel: &InstallChannel) {
    let mut due = tokio::time::Instant::now() + Duration::from_secs(3);
    let mut stop = updater.stop.subscribe();
    let mut streak = 0_u32;
    while !*stop.borrow() {
        if !wait_for_check(&updater.check, &mut stop, due).await { break; }
        {
            let mut state = updater.state.lock();
            if !state.view.checking { state.view.checking = true; state.publish(handle); }
        }
        let check = async {
            match &config.discovery {
                Ok(discovery) => discovery.discover(&updater.version, config.target, channel).await,
                Err(err) => Err(discovery::FetchError::new(&err.message)),
            }
        };
        let result = tokio::select! { outcome = check => outcome, _ = stop.changed() => break };
        let mut state = updater.state.lock();
        // A click can arrive between the timer firing and acquiring state.
        // That click belongs to the check we just ran, not a second request.
        use futures::FutureExt;
        let _ = updater.check.notified().now_or_never();
        state.view.checking = false;
        let now = now_ms();
        state.view.checked_ms = Some(now);
        let delay = match result {
            Ok(offer) => {
                streak = 0;
                if state.view.offer.as_ref().map(|offer| &offer.id) != offer.as_ref().map(|offer| &offer.view.id) {
                    state.view.failure = None;
                }
                state.view.offer = offer.as_ref().map(|offer| offer.view.clone());
                state.offer = offer.map(Arc::new);
                state.view.check_error = None;
                discovery::CADENCE
            }
            Err(err) => {
                streak = streak.saturating_add(1);
                let (delay, check_error) = err.into_view(now, streak);
                state.view.check_error = Some(check_error);
                delay
            }
        };
        due = tokio::time::Instant::now() + delay;
        state.publish(handle);
    }
}

fn recovery_view(attempt: &Attempt) -> Recovery {
    Recovery { attempt_id: attempt.id, from_version: attempt.from_version.clone(), to_version: attempt.to_version.clone(),
        state: attempt.phase, message: format!("{} Your backup stays at {} after you acknowledge this attempt.",
            attempt.message.as_deref().unwrap_or("Desktop update confirmation did not complete. Review the recovery instructions before changing versions."),
            attempt.backup_path.display()),
        backup_path: attempt.backup_path.clone(), docs_url: journal::DOCS_URL }
}

fn health_check(health: &Health, version: &str) -> Option<std::result::Result<(), String>> {
    match health {
        Health::Connected(server) if server == version => Some(Ok(())),
        Health::Connected(server) => Some(Err(format!("The bundled server reported {server}, not Noli {version}."))),
        Health::Failed(reason) => Some(Err(format!("The bundled server could not connect: {reason}"))),
        Health::Pending => None,
    }
}

fn classify_attempt(attempt: &mut Attempt, version: &str) -> bool {
    if attempt.phase.is_recovery() && attempt.phase != Phase::RelaunchFailed { return false; }
    if version == attempt.to_version {
        attempt.phase = Phase::Confirming;
        true
    } else {
        let (phase, message) = if version == attempt.from_version {
            (Phase::Interrupted, "The previous update was interrupted. Noli did not replay it.")
        } else {
            (Phase::HealthFailed, "The running version does not match the recorded update. Noli did not replay it.")
        };
        attempt.phase = phase;
        attempt.message = Some(message.into());
        false
    }
}

async fn reconcile(updater: &Updater, journal: Option<Journal>, ready: watch::Receiver<bool>, timeout: Duration, publish: &(impl Fn(&State) + Sync)) {
    let Some(journal) = journal else { updater.state.lock().unresolved = false; return; };
    let result = tauri::async_runtime::spawn_blocking(move || {
        // Do not create files during read-only discovery on a fresh install.
        if journal.read()?.is_none() { return Ok(None); }
        let lock = match journal.lock_existing() {
            // Successful confirmation may remove the journal after our read.
            Err(error) if error.kind() == std::io::ErrorKind::NotFound && journal.read()?.is_none() => return Ok(None),
            result => result?,
        };
        Ok::<_, std::io::Error>(lock.read()?.map(|attempt| (lock, attempt)))
    }).await;
    let (lock, mut attempt) = match result {
        Ok(Ok(Some(pair))) => pair,
        Ok(Ok(None)) => { updater.state.lock().unresolved = false; return; }
        result => {
            let message = match result { Ok(Err(error)) => error.to_string(), Err(error) => error.to_string(), _ => unreachable!() };
            let mut state = updater.state.lock();
            state.view.failure = Some(Failure { offer_id: None, version: None, stage: Stage::Install, retryable: false,
                message: format!("Could not read the desktop update journal: {message}. Close other copies of Noli, then reopen this copy."), });
            publish(&state);
            return;
        }
    };
    let version = updater.version.to_string();
    if attempt.phase.is_recovery() && !(attempt.phase == Phase::RelaunchFailed && attempt.to_version == version) {
        let mut state = updater.state.lock();
        state.view.recovery = Some(recovery_view(&attempt));
        publish(&state);
        return;
    }
    attempt.updated_ms = now_ms();
    if classify_attempt(&mut attempt, &version) {
        let confirming = attempt.clone();
        let persisted = tauri::async_runtime::spawn_blocking(move || (lock.write(&confirming), lock)).await;
        let lock = match persisted {
            Ok((Ok(()), lock)) => lock,
            Ok((Err(error), _)) => { publish_journal_error(updater, publish, error); return; }
            Err(error) => { publish_journal_error(updater, publish, error); return; }
        };
        confirm_running(updater, lock, attempt, ready, timeout, publish).await;
    } else {
        finish_attempt(updater, lock, attempt, false, publish).await;
    }
}

async fn confirm_running(updater: &Updater, lock: journal::Locked, mut attempt: Attempt, mut ready: watch::Receiver<bool>, timeout: Duration, publish: &(impl Fn(&State) + Sync)) {
    {
        let mut state = updater.state.lock();
        state.view.operation = Some(Operation { offer_id: attempt.offer_id.clone(), version: attempt.to_version.clone(), phase: OperationPhase::Confirming,
            downloaded_bytes: 0, total_bytes: None });
        publish(&state);
    }
    let mut rx = updater.health.subscribe();
    let decision = tokio::time::timeout(timeout, async {
        loop {
            let renderer_ready = *ready.borrow_and_update();
            let health = health_check(&rx.borrow_and_update(), &attempt.to_version);
            match health {
                Some(Err(message)) => return Err(message),
                Some(Ok(())) if renderer_ready => return Ok(()),
                _ => {},
            }
            tokio::select! {
                result = rx.changed() => result.map_err(|_| "The bundled server health stream ended.".to_owned())?,
                result = ready.changed() => result.map_err(|_| "The Noli window readiness stream ended.".to_owned())?,
            }
        }
    }).await.unwrap_or_else(|_| {
        Err(if *ready.borrow() { "The bundled server did not finish connecting within three minutes." }
            else { "The Noli window did not become ready within three minutes." }.into())
    });
    let successful = decision.is_ok();
    if let Err(message) = decision {
        attempt.phase = Phase::HealthFailed;
        attempt.message = Some(message);
    }
    finish_attempt(updater, lock, attempt, successful, publish).await;
}

fn publish_journal_error(updater: &Updater, publish: impl Fn(&State), err: impl std::fmt::Display) {
    let mut state = updater.state.lock();
    state.view.failure = Some(Failure { offer_id: None, version: None, stage: Stage::Install, retryable: false,
        message: format!("Could not reconcile the desktop update journal: {err}. Close other copies of Noli, then reopen this copy."), });
    publish(&state);
}

async fn finish_attempt(updater: &Updater, lock: journal::Locked, mut attempt: Attempt, successful: bool, publish: &(impl Fn(&State) + Sync)) {
    let written = tauri::async_runtime::spawn_blocking(move || {
        attempt.updated_ms = now_ms();
        let result = if successful {
            lock.complete(&attempt, true).or_else(|err| {
                tracing::warn!(%err, "Desktop update journal could not be finalized");
                attempt.phase = Phase::HealthFailed;
                attempt.message = Some(format!("Could not finalize the update: {err}. Review recovery before retrying."));
                lock.write(&attempt)
            })
        } else {
            lock.write(&attempt)
        };
        result.map(|()| attempt)
    }).await;
    let mut state = updater.state.lock();
    state.view.operation = None;
    match written {
        Ok(Ok(attempt)) if successful && attempt.phase != Phase::HealthFailed => {
            tracing::info!(version = %attempt.to_version, server_version = %updater.version, "Desktop update confirmed");
            state.unresolved = false;
            state.view.completed = Some(Completed { from_version: attempt.from_version, version: attempt.to_version });
        }
        Ok(Ok(attempt)) => state.view.recovery = Some(recovery_view(&attempt)),
        result => {
            let message = match result { Ok(Err(error)) => error.to_string(), Err(error) => error.to_string(), _ => unreachable!() };
            drop(state);
            publish_journal_error(updater, publish, message);
            return;
        }
    }
    publish(&state);
}

fn outer_appimage(handle: &AppHandle) -> Option<PathBuf> {
    #[cfg(target_os = "linux")]
    { handle.env().appimage.clone().map(PathBuf::from) }
    #[cfg(not(target_os = "linux"))]
    { let _ = handle; None }
}

pub(crate) fn show_startup_failure(handle: AppHandle, mut message: String) {
    tauri::async_runtime::spawn(async move {
        let appimage = outer_appimage(&handle);
        let recovery = tauri::async_runtime::spawn_blocking(move || {
            let path = channel::canonical_location(appimage.as_deref()?)?;
            Journal::new(&path)?.read().ok().flatten()
        }).await;
        if let Ok(Some(attempt)) = recovery {
            message.push_str(&format!("\n\nA desktop update from {} to {} is unresolved. Do not run the old build against this data. Backup: {}\nRecovery instructions: {}", attempt.from_version, attempt.to_version, attempt.backup_path.display(), journal::DOCS_URL));
        }
        handle.dialog().message(message).title("Noli could not start").kind(tauri_plugin_dialog::MessageDialogKind::Error).show(|_| std::process::exit(1));
    });
}

fn require_main(window: &tauri::WebviewWindow) -> Result<()> {
    if window.label() != "main" {
        return Err(error(ErrorClass::Auth, "desktop_update.main_required", "Desktop updates are available only from Noli's main window."));
    }
    Ok(())
}

#[tauri::command]
pub(crate) async fn desktop_update_state(window: tauri::WebviewWindow, updater: tauri::State<'_, Updater>) -> Result<DesktopUpdateView> {
    require_main(&window)?;
    Ok(updater.state.lock().view.clone())
}

#[tauri::command]
pub(crate) async fn desktop_update_check(window: tauri::WebviewWindow, handle: AppHandle, updater: tauri::State<'_, Updater>) -> Result<DesktopUpdateView> {
    require_main(&window)?;
    let mut state = updater.state.lock();
    if state.request_check(*updater.stop.borrow())? {
        state.publish(&handle);
        updater.check.notify_one();
    }
    Ok(state.view.clone())
}

#[tauri::command]
pub(crate) async fn desktop_update_install(window: tauri::WebviewWindow, handle: AppHandle, updater: tauri::State<'_, Updater>, offer_id: String) -> Result<DesktopUpdateView> {
    require_main(&window)?;
    let mut state = updater.state.lock();
    let stopping = handle.state::<Shutdown>().stopping.load(SeqCst);
    let admission = state.admit(&offer_id, stopping);
    // Re-publish current offer on stale intent even if the preceding event was missed.
    state.publish(&handle);
    if let Some((offer, cancel)) = admission?
        && let (Some(active), Some(config), Some(path)) = (&state.active, &state.config, state.view.install.install_path())
    {
        install::spawn(handle, active.id, Arc::clone(config), offer, path.to_owned(), cancel);
    }
    Ok(state.view.clone())
}

#[tauri::command]
pub(crate) async fn desktop_update_resolve(window: tauri::WebviewWindow, handle: AppHandle, updater: tauri::State<'_, Updater>, attempt_id: uuid::Uuid) -> Result<DesktopUpdateView> {
    require_main(&window)?;
    let conflict = || error(ErrorClass::Conflict, "desktop_update.unresolved_attempt", "The recovery attempt changed. Review the current recovery details.");
    let journal = {
        let mut state = updater.state.lock();
        if state.resolving || state.view.recovery.as_ref().is_none_or(|recovery| recovery.attempt_id != attempt_id) { return Err(conflict()); }
        let journal = state.config.as_ref().and_then(|config| config.journal.clone()).ok_or_else(conflict)?;
        state.resolving = true;
        journal
    };
    let result = tauri::async_runtime::spawn_blocking(move || {
        let lock = journal.lock_existing()?;
        let attempt = lock.read()?.filter(|attempt| attempt.id == attempt_id && attempt.phase.is_recovery())
            .ok_or_else(|| std::io::Error::other("The unresolved attempt changed."))?;
        lock.complete(&attempt, false)
    }).await;
    let mut state = updater.state.lock();
    state.resolving = false;
    result.map_err(|err| error(ErrorClass::Internal, "desktop_update.unresolved_attempt", err.to_string()))?
        .map_err(|err| error(ErrorClass::Conflict, "desktop_update.unresolved_attempt", err.to_string()))?;
    state.view.recovery = None;
    state.view.failure = None;
    state.unresolved = false;
    state.publish(&handle);
    Ok(state.view.clone())
}

#[cfg(test)]
mod tests;
