//! Noli's Tauri shell: a thin client of every machine's `noli-server`.
//!
//! The webview talks only to this shell. The shell keeps the list of known
//! machines (`machines.json` in the app's data dir), one supervised
//! connection per machine ([`noli_client::Pool`]), and does what only the
//! desktop can: native dialogs and opening links. Server state never lives
//! here. Stream events reach a webview only through `client_next`, which it
//! calls after applying the previous batch (see `noli_client::delivery`).

pub mod radio;
pub mod dictation;

use std::path::{Path, PathBuf};
use std::sync::Arc;

use noli_client::{
    BundledServers, ClientCall, ClientInfo, ClientKind, ConnectOptions, MachineView, Pool, PoolConfig,
    PoolEvent, Registry, StreamBatch,
};
use noli_mesh::{MeshClient, MeshRequest, MeshStatus};
use noli_ui_api::{ErrorClass, Retry, StreamRequest, UiCommandResult, UiError};
use tauri::{Emitter, Manager};
use tauri_plugin_dialog::DialogExt;
use tauri_plugin_opener::OpenerExt;

mod editors;
mod attachments;
mod clipboard;
mod radio_playback;
mod radio_output;
mod diagnostics;
mod desktop_update;
// The qualification control socket is Unix-only. Windows qualification drives
// WebView2 over CDP and needs only the update-feed override in desktop_update.
#[cfg(all(feature = "qualification", unix))]
mod qualification;
#[cfg(all(feature = "qualification", unix))]
mod qualification_io;
mod text_export;
#[cfg(target_os = "linux")]
mod browser;
#[cfg(target_os = "linux")]
mod renderer_recovery;

/// Every machine with its connection state, whenever any changes.
pub const MACHINES_EVENT: &str = "noli://machines";

#[derive(Default)]
struct Shutdown {
    ready: tokio::sync::watch::Sender<bool>,
    stopped: std::sync::atomic::AtomicBool,
    stopping: std::sync::atomic::AtomicBool,
    /// Setup failed: the pool, dictation and diagnostics were never managed.
    failed: std::sync::atomic::AtomicBool,
    /// static/webkit-check.js refused this WebView: services started, but the
    /// layout never mounts, so there are no drafts and no draft handshake.
    /// Only settable before `ready` ([`Shutdown::refuse_webview`]).
    unsupported: std::sync::atomic::AtomicBool,
    /// Orders `ready` against `unsupported`: once the UI has reported draft
    /// storage ready, a refusal can no longer switch off draft saving.
    startup: parking_lot::Mutex<()>,
    pending: parking_lot::Mutex<Option<DraftFlush>>,
}

#[derive(Clone, Copy, PartialEq, Eq, serde::Serialize)]
#[serde(rename_all = "snake_case")]
enum ShutdownIntent { Quit, Update }

#[derive(Clone, serde::Serialize)]
#[serde(rename_all = "snake_case")]
enum DraftCancellation { Drafts, Update }

struct DraftFlush {
    id: String,
    intent: ShutdownIntent,
    reply: Option<tokio::sync::oneshot::Sender<bool>>,
    quit_after: bool,
}

type DraftRequest = (String, tokio::sync::oneshot::Receiver<bool>);

/// What a quit or window-close request does.
#[derive(Debug, PartialEq, Eq)]
enum Quit {
    /// Exit with status 1 at once: there are no drafts or services to save.
    StartupFailed,
    /// Save drafts and stop services first ([`request_shutdown`]).
    SaveDrafts,
    /// Stop services, then exit; the UI never started ([`request_service_stop`]).
    StopServices,
    /// Shutdown has completed; let the request through.
    Proceed,
}

impl Shutdown {
    fn complete(&self, request_id: &str, saved: bool) {
        let mut pending = self.pending.lock();
        if let Some(sender) = pending.as_mut().filter(|pending| pending.id == request_id).and_then(|pending| pending.reply.take()) {
            let _ = sender.send(saved);
        }
    }

    fn begin(&self, intent: ShutdownIntent) -> std::result::Result<Option<DraftRequest>, &'static str> {
        use std::sync::atomic::Ordering::SeqCst;
        let mut pending = self.pending.lock();
        if self.stopping.load(SeqCst) {
            if intent == ShutdownIntent::Quit && let Some(pending) = pending.as_mut() && pending.intent == ShutdownIntent::Update {
                pending.quit_after = true;
            }
            return Ok(None);
        }
        if !*self.ready.borrow() { return Err("Draft storage is not ready. Keep Noli open and try again after it finishes loading."); }
        let id = uuid::Uuid::now_v7().to_string();
        let (sender, receiver) = tokio::sync::oneshot::channel();
        *pending = Some(DraftFlush { id: id.clone(), intent, reply: Some(sender), quit_after: false });
        self.stopping.store(true, SeqCst);
        Ok(Some((id, receiver)))
    }

    fn cancel(&self, request_id: &str) -> bool {
        let mut pending = self.pending.lock();
        if pending.as_ref().is_some_and(|pending| pending.id == request_id) {
            let quit_after = pending.take().is_some_and(|pending| pending.quit_after);
            self.stopping.store(false, std::sync::atomic::Ordering::SeqCst);
            return quit_after;
        }
        false
    }

    fn quit_after(&self, request_id: &str) -> bool {
        self.pending.lock().as_ref().is_some_and(|pending| pending.id == request_id && pending.quit_after)
    }

    fn startup_failed(&self) {
        self.failed.store(true, std::sync::atomic::Ordering::SeqCst);
    }

    /// A dead renderer cannot acknowledge draft durability. Cancel an in-flight
    /// handshake as failure, but never interfere once service shutdown began.
    #[cfg(target_os = "linux")]
    fn renderer_terminated(&self) -> bool {
        let mut pending = self.pending.lock();
        if self.failed.load(std::sync::atomic::Ordering::SeqCst)
            || self.stopped.load(std::sync::atomic::Ordering::SeqCst)
            || (self.stopping.load(std::sync::atomic::Ordering::SeqCst) && pending.as_ref().is_none_or(|pending| pending.reply.is_none()))
        { return false; }
        let _startup = self.startup.lock();
        self.ready.send_replace(false);
        if let Some(sender) = pending.as_mut().and_then(|pending| pending.reply.take()) {
            let _ = sender.send(false);
        }
        true
    }

    /// The UI mounted and can save drafts on quit.
    fn drafts_ready(&self) {
        let _startup = self.startup.lock();
        self.ready.send_replace(true);
    }

    /// A startup-only transition: refused once draft storage is ready, or
    /// without a named missing feature.
    fn refuse_webview(&self, missing: &[String]) -> std::result::Result<(), &'static str> {
        if missing.is_empty() || missing.iter().any(|name| name.trim().is_empty()) {
            return Err("A WebView refusal must name the missing features.");
        }
        let _startup = self.startup.lock();
        if *self.ready.borrow() {
            return Err("Noli's window has already started.");
        }
        self.unsupported.store(true, std::sync::atomic::Ordering::SeqCst);
        Ok(())
    }

    fn quit(&self) -> Quit {
        if self.failed.load(std::sync::atomic::Ordering::SeqCst) {
            Quit::StartupFailed
        } else if self.stopped.load(std::sync::atomic::Ordering::SeqCst) {
            Quit::Proceed
        } else if self.unsupported.load(std::sync::atomic::Ordering::SeqCst)
            && !*self.ready.borrow()
        {
            Quit::StopServices
        } else {
            Quit::SaveDrafts
        }
    }
}

#[tauri::command]
fn drafts_shutdown_ready(state: tauri::State<'_, Shutdown>) {
    state.drafts_ready();
}

#[tauri::command]
fn drafts_shutdown_complete(state: tauri::State<'_, Shutdown>, request_id: String, saved: bool) {
    state.complete(&request_id, saved);
}

/// Called by static/webkit-check.js when it replaces the page with install
/// instructions. The root layout then never mounts and never reports draft
/// storage ready, so quitting must not wait for it.
#[tauri::command]
fn webview_unsupported(window: tauri::WebviewWindow, state: tauri::State<'_, Shutdown>, missing: Vec<String>) -> Result<()> {
    if window.label() != "main" {
        return Err(error(ErrorClass::Auth, "webview.main_required", "Only Noli's main window reports its WebView."));
    }
    state.refuse_webview(&missing).map_err(|message| error(ErrorClass::Input, "webview.refusal_rejected", message))?;
    tracing::error!(?missing, "the system WebKit lacks features Noli's window needs");
    Ok(())
}

async fn flush_drafts(handle: &tauri::AppHandle, id: &str, intent: ShutdownIntent, receiver: tokio::sync::oneshot::Receiver<bool>) -> bool {
    #[derive(Clone, serde::Serialize)]
    struct Request<'a> { request_id: &'a str, intent: ShutdownIntent }
    handle.emit_to("main", "noli://drafts-flush", Request { request_id: id, intent }).is_ok()
        && matches!(tokio::time::timeout(std::time::Duration::from_secs(30), receiver).await, Ok(Ok(true)))
}

fn cancel_drafts(handle: &tauri::AppHandle, id: &str, reason: DraftCancellation) {
    #[derive(Clone, serde::Serialize)]
    struct Cancelled<'a> { request_id: &'a str, reason: DraftCancellation }
    let quit_after = handle.state::<Shutdown>().cancel(id);
    let _ = handle.emit_to("main", "noli://drafts-flush-cancelled", Cancelled { request_id: id, reason });
    if quit_after { quit_failed(handle); }
}

fn quit_failed(handle: &tauri::AppHandle) {
    handle.dialog().message("Noli stayed open because it could not safely finish closing. Fix draft storage, attachments or local server errors, then try quitting again.").title("Could not safely quit").show(|_| {});
}

fn request_shutdown(handle: &tauri::AppHandle) {
    let state = handle.state::<Shutdown>();
    let (id, receiver) = match state.begin(ShutdownIntent::Quit) {
        Ok(Some(request)) => request,
        Ok(None) => return,
        Err(message) => {
            if let Some(updater) = handle.try_state::<desktop_update::Updater>() { updater.cancel_staging(handle); }
            handle.dialog().message(message).title("Could not safely quit").show(|_| {});
            return;
        }
    };
    let handle = handle.clone();
    tauri::async_runtime::spawn(async move {
        if let Some(updater) = handle.try_state::<desktop_update::Updater>() { updater.cancel_staging(&handle); }
        if !flush_drafts(&handle, &id, ShutdownIntent::Quit, receiver).await {
            cancel_drafts(&handle, &id, DraftCancellation::Drafts);
            quit_failed(&handle);
            return;
        }
        stop_and_exit(handle).await;
    });
}

/// Quit without the draft handshake when the UI never started or its renderer died.
fn request_service_stop(handle: &tauri::AppHandle) {
    let state = handle.state::<Shutdown>();
    let _pending = state.pending.lock();
    if state.stopping.swap(true, std::sync::atomic::Ordering::SeqCst) { return; }
    let handle = handle.clone();
    tauri::async_runtime::spawn(stop_and_exit(handle));
}

async fn stop_and_exit(handle: tauri::AppHandle) {
    stop_services(&handle).await;
    exit_after_stop(&handle);
}

/// Stops what `start` began and drains diagnostics, without exiting yet.
async fn stop_services(handle: &tauri::AppHandle) {
    if let Some(updater) = handle.try_state::<desktop_update::Updater>() {
        updater.cancel_staging(handle);
        updater.stop();
    }
    handle.state::<radio::RadioState>().shutdown();
    radio_playback::close_owner(handle, "main");
    handle.state::<dictation::DictationState>().shutdown();
    handle.state::<Arc<Pool>>().inner().shutdown().await;
    // The process exits without running destructors: drain queued
    // diagnostics now, on the blocking pool.
    let log = diagnostics::log(handle);
    if !matches!(tauri::async_runtime::spawn_blocking(move || log.close()).await, Ok(Ok(()))) {
        tracing::warn!("Client diagnostics could not be written before exit");
    }
}

fn exit_after_stop(handle: &tauri::AppHandle) {
    handle.state::<Shutdown>().stopped.store(true, std::sync::atomic::Ordering::SeqCst);
    handle.exit(0);
}
type Result<T, E = UiError> = std::result::Result<T, E>;

fn error(class: ErrorClass, code: &str, message: impl Into<String>) -> UiError {
    UiError {
        class,
        code: code.into(),
        message: message.into(),
        correlation_id: uuid::Uuid::now_v7().to_string(),
        retry: Retry::Never,
    }
}

fn pool(state: &tauri::State<'_, Arc<Pool>>) -> Arc<Pool> {
    Arc::clone(state.inner())
}

#[tauri::command]
fn client_machines(pool: tauri::State<'_, Arc<Pool>>) -> Vec<MachineView> {
    pool.machines()
}

fn require_main_webview(label: &str) -> Result<()> {
    if label != "main" {
        return Err(error(
            ErrorClass::Auth,
            "mesh.main_webview_required",
            "Mesh management is available only from Noli's main window.",
        ));
    }
    Ok(())
}

#[tauri::command]
async fn mesh_status(
    window: tauri::WebviewWindow,
    pool: tauri::State<'_, Arc<Pool>>,
) -> Result<MeshStatus> {
    require_main_webview(window.label())?;
    self::pool(&pool).sync_mesh().await
}

/// This device's pairing QR code (noli#27), from the helper's current status,
/// never from what the webview supplies. Showing it changes nothing: a phone
/// that scans it still pairs through the comparison flow approved here.
#[tauri::command]
async fn mesh_pairing_hint(
    window: tauri::WebviewWindow,
    pool: tauri::State<'_, Arc<Pool>>,
) -> Result<noli_mesh::PairingHintCode> {
    require_main_webview(window.label())?;
    let status = self::pool(&pool).sync_mesh().await?;
    let now_ms = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |elapsed| i64::try_from(elapsed.as_millis()).unwrap_or(i64::MAX));
    noli_mesh::PairingHint::for_status(&status, now_ms)
        .and_then(noli_mesh::PairingHintCode::new)
        .map_err(|e| error(ErrorClass::Unavailable, "mesh.pairing_hint_unavailable", e.to_string()))
}

#[tauri::command]
async fn mesh_request(
    window: tauri::WebviewWindow,
    app: tauri::AppHandle,
    pool: tauri::State<'_, Arc<Pool>>,
    request: MeshRequest,
) -> Result<serde_json::Value> {
    require_main_webview(window.label())?;
    let log = diagnostics::log(&app);
    let started = std::time::Instant::now();
    let result = self::pool(&pool).mesh_request(request).await;
    if result.is_err() || log.verbose() {
        let mut event = log.event(noli_ui_api::DiagnosticsSubsystem::Mesh, noli_ui_api::DiagnosticsLayer::Client, noli_ui_api::DiagnosticsOperation::MeshRequest,
            if result.is_ok() { noli_ui_api::DiagnosticsOutcome::Succeeded } else { noli_ui_api::DiagnosticsOutcome::Failed });
        event.duration_ms = Some(started.elapsed().as_millis().min(u64::MAX as u128) as u64);
        if let Err(error) = &result {
            event.error_class = Some(error.class);
            event.correlation_id = Some(log.token(&error.correlation_id));
        }
        diagnostics::record(log, event).await;
    }
    result
}

#[tauri::command]
async fn machine_update(
    pool: tauri::State<'_, Arc<Pool>>,
    machine_id: String,
    label: String,
) -> Result<MachineView> {
    self::pool(&pool).update(&machine_id, &label).await
}

#[tauri::command]
fn machine_reconnect(pool: tauri::State<'_, Arc<Pool>>, machine_id: String) -> Result<()> {
    pool.reconnect(&machine_id)
}

#[tauri::command]
async fn client_call(
    app: tauri::AppHandle,
    pool: tauri::State<'_, Arc<Pool>>,
    machine_id: String,
    call: ClientCall,
) -> Result<UiCommandResult> {
    let log = diagnostics::log(&app);
    let mut event = log.command_event(noli_ui_api::DiagnosticsLayer::Client, &call.command, noli_ui_api::DiagnosticsOutcome::Started);
    event.machine_id = Some(log.token(&machine_id));
    let started = std::time::Instant::now();
    let result = self::pool(&pool).call(&machine_id, call).await;
    if result.is_err() || log.verbose() {
        event.duration_ms = Some(started.elapsed().as_millis().min(u64::MAX as u128) as u64);
        event.outcome = if result.is_ok() { noli_ui_api::DiagnosticsOutcome::Succeeded } else { noli_ui_api::DiagnosticsOutcome::Failed };
        if let Err(error) = &result {
            event.error_class = Some(error.class);
            event.correlation_id = Some(log.token(&error.correlation_id));
        }
        diagnostics::record(log, event).await;
    }
    result
}

/// Sign-in traffic stays in native memory and on one authenticated connection.
#[tauri::command]
async fn forge_login_configuration(window: tauri::WebviewWindow, pool: tauri::State<'_, Arc<Pool>>,
    machine_id: String, origin: noli_ui_api::ForgeOriginId) -> Result<noli_ui_api::ForgeLoginConfiguration>
{
    require_main_webview(window.label())?;
    self::pool(&pool).forge_login_configuration(&machine_id, origin).await
}

#[tauri::command]
fn forge_login_begin(app: tauri::AppHandle, window: tauri::WebviewWindow, pool: tauri::State<'_, Arc<Pool>>,
    machine_id: String, request: noli_ui_api::ForgeLoginBegin, configuration_revision: String) -> Result<noli_ui_api::ForgeLoginView>
{
    require_main_webview(window.label())?;
    pool.forge_login_begin(window.label(), &machine_id, request, configuration_revision, move |url| async move {
        links_open(app, url).await.map_err(|_| error(ErrorClass::Unavailable, "forge.login.browser", "Could not open the sign-in browser."))
    })
}

#[tauri::command]
async fn forge_login_observe(window: tauri::WebviewWindow, pool: tauri::State<'_, Arc<Pool>>,
    machine_id: String, id: String, after: u64) -> Result<noli_ui_api::ForgeLoginView>
{
    require_main_webview(window.label())?;
    self::pool(&pool).forge_login_observe(window.label(), &machine_id, &id, after).await
}

#[tauri::command]
fn forge_login_cancel(window: tauri::WebviewWindow, pool: tauri::State<'_, Arc<Pool>>,
    machine_id: String, id: String) -> Result<()>
{
    require_main_webview(window.label())?;
    pool.forge_login_cancel(window.label(), &machine_id, &id)
}

/// Registers the calling webview as a stream consumer. A reloaded page
/// calls this again, which closes the streams its previous page opened.
#[tauri::command]
fn client_attach(webview: tauri::Webview, pool: tauri::State<'_, Arc<Pool>>) {
    pool.attach(webview.label());
}

#[tauri::command]
fn client_open(
    webview: tauri::Webview,
    pool: tauri::State<'_, Arc<Pool>>,
    machine_id: String,
    stream: StreamRequest,
) -> Result<u64> {
    self::pool(&pool).open(webview.label(), &machine_id, stream)
}

#[tauri::command]
fn client_close(
    webview: tauri::Webview,
    pool: tauri::State<'_, Arc<Pool>>,
    machine_id: String,
    stream_id: u64,
) {
    pool.close(webview.label(), &machine_id, stream_id);
}

/// The calling webview's next batch of stream events, after it applied
/// batch `applied` (0 before the first). This is the acknowledgement: the
/// shell holds at most one unacknowledged batch per webview and sends
/// nothing it wasn't asked for. Asking again with the same `applied` after
/// a lost response returns the same batch. `None` once the webview is no
/// longer a consumer (it reattached or closed).
#[tauri::command]
async fn client_next(
    webview: tauri::Webview,
    pool: tauri::State<'_, Arc<Pool>>,
    applied: u64,
) -> Result<Option<StreamBatch>> {
    let pool = Arc::clone(&pool);
    Ok(pool.next_batch(webview.label(), applied).await)
}

/// The native folder picker; `create` asks where a new folder should go.
#[tauri::command]
async fn dialog_pick_folder(app: tauri::AppHandle, create: bool) -> Result<Option<String>> {
    let (tx, rx) = tokio::sync::oneshot::channel();
    let dialog = app.dialog().file();
    if create {
        dialog
            .set_title("New project folder")
            .set_file_name("new-project")
            .save_file(move |p| {
                let _ = tx.send(p);
            });
    } else {
        dialog
            .set_title("Add project folder")
            .pick_folder(move |p| {
                let _ = tx.send(p);
            });
    }
    let picked = rx.await.map_err(|_| {
        error(
            ErrorClass::Internal,
            "dialog_closed",
            "The folder dialog closed unexpectedly.",
        )
    })?;
    picked
        .map(|p| {
            p.into_path()
                .map(|p| p.to_string_lossy().into_owned())
                .map_err(|e| error(ErrorClass::Input, "invalid_path", e.to_string()))
        })
        .transpose()
}

/// Opens an http(s) URL in the system browser.
#[tauri::command]
async fn links_open(app: tauri::AppHandle, url: String) -> Result<()> {
    let parsed = tauri::Url::parse(&url).map_err(|_| {
        error(
            ErrorClass::Input,
            "invalid_url",
            "Enter an http or https URL.",
        )
    })?;
    if !matches!(parsed.scheme(), "http" | "https") || parsed.host_str().is_none() {
        return Err(error(
            ErrorClass::Input,
            "invalid_url",
            "Only http and https URLs can be opened.",
        ));
    }
    #[cfg(target_os = "linux")]
    if std::env::var_os("APPDIR").is_some_and(|value| !value.is_empty()) {
        return tauri::async_runtime::spawn_blocking(move || browser::open(parsed.as_str()))
            .await
            .map_err(|e| error(ErrorClass::Internal, "open_url_failed", e.to_string()))?
            .map_err(|e| error(ErrorClass::Internal, "open_url_failed", e.to_string()));
    }
    app.opener()
        .open_url(parsed.as_str(), None::<&str>)
        .map_err(|e| error(ErrorClass::Internal, "open_url_failed", e.to_string()))
}

/// `NOLI_*` overrides point development and smoke runs at scratch
/// directories, so they never touch real data.
fn env_dir(key: &str) -> Option<PathBuf> {
    std::env::var_os(key)
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
}

/// Where setup reads and writes, resolved before anything is created.
struct StartupPaths {
    data_dir: PathBuf,
    bundle_dir: PathBuf,
    dictation_dir: PathBuf,
}

fn startup_paths(app: &tauri::App) -> std::result::Result<StartupPaths, String> {
    let app_data_dir = || {
        app.path()
            .app_data_dir()
            .map_err(|err| format!("Noli could not resolve its application data directory: {err}"))
    };
    let data_dir = match env_dir("NOLI_DATA_DIR") {
        Some(dir) => dir,
        None => app_data_dir()?,
    };
    let bundle_dir = match env_dir("NOLI_SERVER_BUNDLE_DIR") {
        Some(dir) => dir,
        None => resource_dir(app.package_info(), &app.env())?.join("servers"),
    };
    Ok(StartupPaths { data_dir, bundle_dir, dictation_dir: app_data_dir()? })
}

/// What setup builds before it starts the pool, the mesh timer or any window.
struct Prepared {
    data_dir: PathBuf,
    bundle_dir: PathBuf,
    diagnostics: Arc<noli_diagnostics::DiagnosticsLog>,
    registry: Registry,
    dictation: dictation::DictationState,
}

impl Prepared {
    /// Undoes [`prepare`] when a later setup step fails, without making the
    /// UI thread wait.
    fn abandon(self) {
        self.dictation.shutdown();
        release_off_ui_thread(self);
    }
}

/// Dropping the diagnostics log joins its writer, which may still be loading
/// retained history. Do it on the blocking pool; nothing waits for it.
fn release_off_ui_thread<T: Send + 'static>(value: T) {
    drop(tauri::async_runtime::spawn_blocking(move || drop(value)));
}

/// The fallible, windowless part of setup. The dictation worker starts last
/// and applies no saved settings until [`start`], so a failure leaves nothing
/// running.
fn prepare(paths: StartupPaths, app: Option<tauri::AppHandle>) -> std::result::Result<Prepared, String> {
    let StartupPaths { data_dir, bundle_dir, dictation_dir } = paths;
    std::fs::create_dir_all(&data_dir)
        .map_err(|err| format!("Noli could not create its data directory {}: {err}", data_dir.display()))?;
    // Cheap: opening reads only the key. History is loaded, authenticated and
    // compacted on the diagnostics writer thread, not this (main) thread.
    let diagnostics = noli_diagnostics::DiagnosticsLog::open(&data_dir.join("client-diagnostics"))
        .map_err(|err| format!("Noli could not open its diagnostics log: {err}"))?;
    let rest = Registry::load(data_dir.join("machines.json"))
        .map_err(|err| format!("Noli could not load its machine list: {err}"))
        .and_then(|registry| {
            dictation::DictationState::new(app, dictation_dir)
                .map(|dictation| (registry, dictation))
                .map_err(|err| format!("Noli could not prepare dictation: {err}"))
        });
    match rest {
        Ok((registry, dictation)) => {
            Ok(Prepared { data_dir, bundle_dir, diagnostics: Arc::new(diagnostics), registry, dictation })
        }
        Err(message) => {
            release_off_ui_thread(diagnostics);
            Err(message)
        }
    }
}

fn prepare_app(app: &mut tauri::App) -> std::result::Result<Prepared, String> {
    let prepared = prepare(startup_paths(app)?, Some(app.handle().clone()))?;
    // Last, so a failure here has only `prepare` to undo.
    if let Err(err) = radio_playback::setup(app) {
        prepared.abandon();
        return Err(format!("Noli could not create its radio playback window: {err}"));
    }
    Ok(prepared)
}

/// Starts what [`prepare_app`] built. Nothing here can fail.
fn start(app: &tauri::App, prepared: Prepared) {
    let Prepared { data_dir, bundle_dir, diagnostics, registry, dictation } = prepared;
    diagnostics::start_maintenance(&diagnostics);
    let diagnostic_log = Arc::clone(&diagnostics);
    app.manage(diagnostics::ClientDiagnostics(diagnostics));
    dictation.apply_saved();
    app.manage(dictation);
    let version = app.package_info().version.to_string();
    let bundles = Arc::new(BundledServers::new(bundle_dir));
    // setup runs on the native UI thread: read the name with gethostname(2)
    // rather than spawning and waiting for a `hostname` process.
    let host = noli_client::Machine::this_device().hostname.unwrap_or_default();
    let mut options = ConnectOptions::new(ClientInfo {
        name: "Noli".into(),
        version,
        device: host,
        kind: Some(ClientKind::Desktop),
    });
    options.stream_window = 32;
    let local_server_dir = env_dir("NOLI_SERVER_DIR").unwrap_or_else(|| {
        // Unlike app_data_dir, this short path fits Unix sun_path limits.
        std::env::var_os("HOME")
            .map(PathBuf::from)
            .unwrap_or_else(std::env::temp_dir)
            .join(".noli/app-server")
    });
    let config = PoolConfig {
        bundles,
        options,
        mesh: MeshClient::new(local_server_dir.join("mesh.sock")),
        local_server_dir,
        local_data_dir: data_dir,
    };
    let handle = app.handle().clone();
    let connections = diagnostics::ConnectionObserver::default();
    let sink = Arc::new(move |event: PoolEvent| {
        let PoolEvent::Machines(machines) = event;
        desktop_update::observe_machines(&handle, &machines);
        connections.observe(&diagnostic_log, &machines);
        if let Err(err) = handle.emit(MACHINES_EVENT, machines) {
            tracing::error!(error = %err, "event could not be emitted");
        }
    });
    // The pool's tasks run on Tauri's Tokio runtime.
    let pool = tauri::async_runtime::block_on(async { Pool::start(registry, config, sink) });
    let weak = Arc::downgrade(&pool);
    let handle = app.handle().clone();
    tauri::async_runtime::spawn(async move {
        let mut tick = tokio::time::interval(std::time::Duration::from_secs(2));
        tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
        loop {
            tick.tick().await;
            let shutdown = handle.state::<Shutdown>();
            if shutdown.stopped.load(std::sync::atomic::Ordering::SeqCst) { break; }
            if shutdown.stopping.load(std::sync::atomic::Ordering::SeqCst) { continue; }
            let Some(pool) = weak.upgrade() else { break; };
            // Without a helper socket the tick makes no request; with
            // unchanged grants it only probes; failures back off. An
            // absent/offline helper never prevents local work. The
            // Machines page reports its concrete error on demand.
            pool.mesh_tick().await;
        }
    });
    app.manage(pool);
    desktop_update::start(app.handle().clone());
}

/// Tauri reduces every resource-directory failure to "unknown path". Resolve
/// it directly to keep the cause: on macOS, Tauri refuses a launch path that
/// passes through a symbolic link (`/tmp` is one, to `/private/tmp`).
fn resource_dir(package: &tauri::PackageInfo, env: &tauri::Env) -> std::result::Result<PathBuf, String> {
    tauri::utils::platform::resource_dir(package, env)
        .map_err(|err| resource_dir_failure(std::env::current_exe().ok().as_deref(), &err))
}

fn resource_dir_failure(exe: Option<&Path>, err: &dyn std::fmt::Display) -> String {
    let message = format!("Noli could not locate its bundled resources: {err}");
    // Only names the real location for the user; resources are never loaded
    // through it, so Tauri's symlink check stays in force.
    let Some(real) = exe.and_then(|exe| exe.canonicalize().ok().filter(|real| real != exe)) else {
        return message;
    };
    let bundle = real
        .ancestors()
        .find(|path| path.extension().is_some_and(|extension| extension == "app"))
        .unwrap_or(&real);
    format!(
        "{message}\n\nNoli was started through a symbolic link. Open it from its real location instead: {}",
        bundle.display()
    )
}

/// Tauri panics on a setup error, and on macOS that panic aborts the process
/// inside the launch callback. Show the cause instead, then exit.
fn startup_failed(app: &tauri::App, message: String) {
    // First, so quitting while the dialog is open exits with status 1.
    app.state::<Shutdown>().startup_failed();
    tracing::error!(error = %message, "noli failed to start");
    // rfd attaches the dialog to the main window as a sheet on macOS, so
    // that window stays visible behind it.
    desktop_update::show_startup_failure(app.handle().clone(), message);
}

fn instrument_commands(
    handler: impl Fn(tauri::ipc::Invoke<tauri::Wry>) -> bool + Send + Sync + 'static,
) -> impl Fn(tauri::ipc::Invoke<tauri::Wry>) -> bool + Send + Sync + 'static {
    #[cfg(all(feature = "qualification", unix))]
    { qualification::time_commands(handler) }
    #[cfg(not(all(feature = "qualification", unix)))]
    { handler }
}

pub fn run() {
    tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env()
                .unwrap_or_else(|_| tracing_subscriber::EnvFilter::new("info")),
        )
        .init();

    let builder = tauri::Builder::default();
    #[cfg(all(feature = "qualification", unix))]
    let builder = builder.plugin(qualification::plugin());
    let app = builder
        // Linux may deliver run events before the setup callback initializes the pool.
        .manage(Shutdown::default())
        .manage(radio::RadioState::default())
        .manage(radio_playback::PlaybackState::default())
        .manage(attachments::AttachmentState::default())
        .plugin(tauri_plugin_dialog::init())
        .plugin(tauri_plugin_updater::Builder::new().build())
        // No JS plugin permissions are granted; link opening goes through
        // `links_open`'s explicit http(s) validation.
        .plugin(
            tauri_plugin_opener::Builder::new()
                .open_js_links_on_click(false)
                .build(),
        )
        .setup(|app| {
            app.manage(desktop_update::Updater::new(app.package_info().version.clone()));
            #[cfg(target_os = "linux")]
            if let Err(message) = renderer_recovery::install(app) {
                startup_failed(app, message);
                return Ok(());
            }
            match prepare_app(app) {
                Ok(prepared) => start(app, prepared),
                Err(message) => startup_failed(app, message),
            }
            // An error here would make Tauri panic.
            Ok(())
        })
        .invoke_handler(instrument_commands(tauri::generate_handler![
            client_machines,
            mesh_status,
            mesh_pairing_hint,
            mesh_request,
            machine_update,
            machine_reconnect,
            client_call,
            diagnostics::client_diagnostics_get,
            diagnostics::client_diagnostics_export,
            diagnostics::client_diagnostics_capture,
            diagnostics::client_diagnostics_record_ui,
            client_attach,
            client_open,
            client_close,
            client_next,
            forge_login_configuration,
            forge_login_begin,
            forge_login_observe,
            forge_login_cancel,
            dialog_pick_folder,
            links_open,
            editors::editors_list,
            editors::editors_open,
            attachments::attachment_save,
            attachments::attachment_cancel,
            text_export::text_file_save,
            clipboard::clipboard_image,
            drafts_shutdown_ready,
            drafts_shutdown_complete,
            desktop_update::desktop_update_state,
            desktop_update::desktop_update_check,
            desktop_update::desktop_update_install,
            desktop_update::desktop_update_resolve,
            webview_unsupported,
            radio::radio_samples_start,
            radio::radio_samples_stop,
            radio::radio_samples_read,
            radio_playback::radio_playback_control,
            radio_playback::radio_playback_status,
            radio_playback::radio_playback_ready,
            radio_playback::radio_playback_timeout,
            dictation::dictation_status,
            dictation::dictation_configure,
            dictation::dictation_delete,
            dictation::dictation_cancel_download,
            dictation::dictation_microphones,
            dictation::dictation_start,
            dictation::dictation_stop,
            dictation::dictation_cancel,
        ]))
        .build(tauri::generate_context!());

    match app {
        Ok(app) => app.run(|handle, event| {
            let quit = handle.state::<Shutdown>().quit();
            match event {
                tauri::RunEvent::WindowEvent { label, event: tauri::WindowEvent::Destroyed, .. } => {
                    handle.state::<radio::RadioState>().stop_window(&label);
                    radio_playback::close_owner(handle, &label);
                    // A closed window's streams and undelivered events go with it.
                    if let Some(pool) = handle.try_state::<Arc<Pool>>() {
                        pool.detach(&label);
                    }
                }
                tauri::RunEvent::Exit => {
                    handle.state::<radio::RadioState>().shutdown();
                    if let Some(dictation) = handle.try_state::<dictation::DictationState>() {
                        dictation.shutdown();
                    }
                    // Other exit paths (the OS ending the session) also drain
                    // queued diagnostics; the queue is bounded.
                    if let Some(diagnostics) = handle.try_state::<diagnostics::ClientDiagnostics>() {
                        let _ = diagnostics.0.close();
                    }
                }
                tauri::RunEvent::ExitRequested { api, .. } => match quit {
                    Quit::StartupFailed => std::process::exit(1),
                    Quit::SaveDrafts => {
                        api.prevent_exit();
                        request_shutdown(handle);
                    }
                    Quit::StopServices => {
                        api.prevent_exit();
                        request_service_stop(handle);
                    }
                    Quit::Proceed => {}
                },
                tauri::RunEvent::WindowEvent { event: tauri::WindowEvent::CloseRequested { api, .. }, .. } => match quit {
                    Quit::StartupFailed => std::process::exit(1),
                    Quit::SaveDrafts => {
                        api.prevent_close();
                        request_shutdown(handle);
                    }
                    Quit::StopServices => {
                        api.prevent_close();
                        request_service_stop(handle);
                    }
                    Quit::Proceed => {}
                },
                _ => {}
            }
        }),
        Err(err) => {
            tracing::error!(error = %err, "noli failed to start");
            std::process::exit(1);
        }
    }
}

#[cfg(test)]
mod shutdown_tests {
    use super::{Quit, Shutdown};

    #[cfg(target_os = "linux")]
    #[tokio::test]
    async fn renderer_loss_revokes_readiness_and_fails_pending_draft_save() {
        let state = Shutdown::default();
        state.drafts_ready();
        #[allow(clippy::unwrap_used)]
        let (id, receiver) = state.begin(super::ShutdownIntent::Quit).unwrap().unwrap();
        assert!(state.renderer_terminated());
        state.complete(&id, true);
        assert_eq!(receiver.await, Ok(false));
        assert!(!*state.ready.borrow());
        state.cancel(&id);
        assert!(!state.stopping.load(std::sync::atomic::Ordering::SeqCst));
        assert_eq!(state.quit(), Quit::SaveDrafts);
        state.drafts_ready();
        assert!(*state.ready.borrow());
    }

    #[tokio::test]
    #[allow(clippy::unwrap_used)]
    async fn quit_joins_the_update_draft_flush_and_failed_ack_leaves_noli_open() {
        use super::ShutdownIntent::{Quit as QuitIntent, Update};
        let state = Shutdown::default();
        state.drafts_ready();
        let (id, receiver) = state.begin(Update).unwrap().unwrap();
        assert!(state.begin(QuitIntent).unwrap().is_none(), "must not start a second shutdown");
        assert!(state.quit_after(&id));
        state.complete(&id, false);
        assert_eq!(receiver.await, Ok(false));
        assert!(state.cancel(&id), "a joined quit reports ordinary quit failure");
        assert_eq!(state.quit(), Quit::SaveDrafts);
        assert!(state.begin(Update).unwrap().is_some(), "failed drafts must release the fence");
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn intentional_service_shutdown_does_not_offer_renderer_recovery() {
        let state = Shutdown::default();
        state.drafts_ready();
        state.stopping.store(true, std::sync::atomic::Ordering::SeqCst);
        assert!(!state.renderer_terminated());
        assert!(*state.ready.borrow());
        assert!(state.stopping.load(std::sync::atomic::Ordering::SeqCst));
    }

    /// #241: quitting while the startup error is shown exits with status 1
    /// and never reaches `request_shutdown`, whose draft-save handshake and
    /// pool/dictation lookups assume setup succeeded.
    #[test]
    fn quit_after_failed_startup_skips_draft_saving() {
        let state = Shutdown::default();
        assert_eq!(state.quit(), Quit::SaveDrafts);
        state.drafts_ready();
        state.startup_failed();
        assert_eq!(state.quit(), Quit::StartupFailed);
        state.stopped.store(true, std::sync::atomic::Ordering::SeqCst);
        assert_eq!(state.quit(), Quit::StartupFailed);
    }

    #[test]
    fn completed_shutdown_lets_quit_through() {
        let state = Shutdown::default();
        state.stopped.store(true, std::sync::atomic::Ordering::SeqCst);
        assert_eq!(state.quit(), Quit::Proceed);
    }

    /// An unsupported WebView never mounts the layout, so draft storage never
    /// reports ready. Quit must stop services and exit instead of looping on
    /// "Draft storage is not ready" (review of !309).
    #[test]
    fn quit_after_webview_refusal_stops_services_without_drafts() {
        let state = Shutdown::default();
        state.refuse_webview(&["Popover API".into()]).unwrap();
        assert!(!*state.ready.borrow());
        assert_eq!(state.quit(), Quit::StopServices);
        state.stopped.store(true, std::sync::atomic::Ordering::SeqCst);
        assert_eq!(state.quit(), Quit::Proceed);
        // A failed setup started no services, so it still exits at once.
        let failed = Shutdown::default();
        failed.refuse_webview(&["Popover API".into()]).unwrap();
        failed.startup_failed();
        assert_eq!(failed.quit(), Quit::StartupFailed);
    }

    /// Re-review of !309: once the UI is up, a late `webview_unsupported`
    /// (or one naming nothing) must not switch Quit away from saving drafts.
    #[test]
    fn late_or_empty_webview_refusal_cannot_disable_draft_saving() {
        let state = Shutdown::default();
        assert!(state.refuse_webview(&[]).is_err());
        assert!(state.refuse_webview(&[" ".into()]).is_err());
        assert_eq!(state.quit(), Quit::SaveDrafts);
        state.drafts_ready();
        assert!(state.refuse_webview(&["Popover API".into()]).is_err());
        assert!(!state.unsupported.load(std::sync::atomic::Ordering::SeqCst));
        assert_eq!(state.quit(), Quit::SaveDrafts);
        // Even a refusal recorded first yields to a UI that did start.
        let raced = Shutdown::default();
        raced.refuse_webview(&["Popover API".into()]).unwrap();
        raced.drafts_ready();
        assert_eq!(raced.quit(), Quit::SaveDrafts);
    }

    /// Readiness and refusal racing from many threads: whenever draft storage
    /// ended up ready, Quit saves drafts.
    #[test]
    fn concurrent_readiness_and_refusal_never_skip_draft_saving() {
        for _ in 0..200 {
            let state = std::sync::Arc::new(Shutdown::default());
            let threads: Vec<_> = (0..4).map(|index| {
                let state = state.clone();
                std::thread::spawn(move || if index % 2 == 0 { state.drafts_ready(); } else { let _ = state.refuse_webview(&["Popover API".into()]); })
            }).collect();
            for thread in threads { thread.join().unwrap(); }
            assert!(*state.ready.borrow());
            assert_eq!(state.quit(), Quit::SaveDrafts);
        }
    }

    #[tokio::test]
    async fn stale_acknowledgement_cannot_release_current_quit() {
        let state = Shutdown::default();
        state.drafts_ready();
        let (id, mut receiver) = state.begin(super::ShutdownIntent::Quit).unwrap().unwrap();
        state.complete("expired", true);
        assert!(matches!(receiver.try_recv(), Err(tokio::sync::oneshot::error::TryRecvError::Empty)));
        state.complete(&id, true);
        assert_eq!(receiver.await, Ok(true));
    }

    #[tokio::test]
    async fn failed_save_cannot_authorize_exit() {
        let state = Shutdown::default();
        state.drafts_ready();
        let (id, receiver) = state.begin(super::ShutdownIntent::Quit).unwrap().unwrap();
        state.complete(&id, false);
        assert_eq!(receiver.await, Ok(false));
        assert!(!state.stopped.load(std::sync::atomic::Ordering::SeqCst));
    }
}

#[cfg(test)]
mod startup_lifecycle_tests {
    use super::{StartupPaths, prepare};
    use std::path::Path;

    fn paths(root: &Path) -> StartupPaths {
        StartupPaths {
            data_dir: root.join("data"),
            bundle_dir: root.join("servers"),
            dictation_dir: root.join("app-data"),
        }
    }

    /// #241: the first fallible step fails before anything is created.
    #[test]
    fn early_failure_prepares_nothing() {
        let root = tempfile::tempdir().unwrap();
        let paths = paths(root.path());
        std::fs::write(&paths.data_dir, b"not a directory").unwrap();
        let data_dir = paths.data_dir.clone();
        let Err(message) = prepare(paths, None) else { panic!("a file cannot be the data directory") };
        assert!(
            message.starts_with(&format!("Noli could not create its data directory {}: ", data_dir.display())),
            "{message}"
        );
        assert!(!root.path().join("app-data").exists(), "dictation was not prepared");
    }

    /// #241: the last fallible step fails after diagnostics opened. Nothing
    /// is returned to start, and the dictation worker never spawned.
    #[test]
    fn late_failure_returns_the_cause_and_starts_nothing() {
        let root = tempfile::tempdir().unwrap();
        let paths = paths(root.path());
        std::fs::write(&paths.dictation_dir, b"not a directory").unwrap();
        let Err(message) = prepare(paths, None) else { panic!("a file cannot hold dictation models") };
        assert!(message.starts_with("Noli could not prepare dictation: "), "{message}");
        assert!(root.path().join("data/client-diagnostics/diagnostics").is_dir(), "diagnostics had opened");
    }

    /// Waits for the background release of an abandoned diagnostics log.
    async fn released<T>(value: &std::sync::Weak<T>) -> bool {
        for _ in 0..500 {
            if value.upgrade().is_none() {
                return true;
            }
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        }
        false
    }

    /// #241: a failure after `prepare` (the playback window) stops what it
    /// started before the error dialog waits.
    #[tokio::test]
    async fn abandoning_preparation_stops_its_services() {
        let root = tempfile::tempdir().unwrap();
        let Ok(prepared) = prepare(paths(root.path()), None) else { panic!("preparation succeeds") };
        let diagnostics = std::sync::Arc::downgrade(&prepared.diagnostics);
        let dictation = prepared.dictation.clone();
        prepared.abandon();
        assert!(released(&diagnostics).await, "the diagnostics log closed off the UI thread");
        assert_eq!(
            dictation.configure(Some(true), None, None).await.err().as_deref(),
            Some("Dictation is shutting down")
        );
    }

    /// #241: saved settings that enable dictation start nothing during
    /// `prepare`; they apply in `start`, so an abandoned startup never begins
    /// a configure, model load or download.
    #[tokio::test]
    async fn saved_dictation_settings_wait_for_start() {
        const SAVED: &[u8] = br#"{"enabled":true,"selected_model":"parakeet-tdt-0.6b-v3","microphone":null}"#;
        let root = tempfile::tempdir().unwrap();
        let paths = paths(root.path());
        let settings = paths.dictation_dir.join("dictation/settings.json");
        std::fs::create_dir_all(settings.parent().unwrap()).unwrap();
        std::fs::write(&settings, SAVED).unwrap();
        let Ok(prepared) = prepare(paths, None) else { panic!("preparation succeeds") };
        let dictation = prepared.dictation.clone();
        assert!(dictation.status().enabled, "the saved settings enable a catalog model");
        // A configure would persist the settings before it loads or downloads.
        tokio::time::sleep(std::time::Duration::from_millis(200)).await;
        assert_eq!(std::fs::read(&settings).unwrap(), SAVED, "no configure ran");
        prepared.abandon();
        tokio::time::sleep(std::time::Duration::from_millis(200)).await;
        let status = dictation.status();
        assert!(status.download.is_none() && status.error.is_none(), "{status:?}");
        assert_eq!(std::fs::read(&settings).unwrap(), SAVED, "no configure ran");
    }
}

#[cfg(test)]
mod mesh_tests {
    #[test]
    fn mesh_management_requires_main_webview_at_runtime() {
        assert!(super::require_main_webview("main").is_ok());
        for label in ["", "ungranted", "main-child", "Main"] {
            assert_eq!(
                super::require_main_webview(label).unwrap_err().code,
                "mesh.main_webview_required"
            );
        }
    }
}

#[cfg(test)]
#[cfg(unix)]
mod startup_tests {
    use super::resource_dir_failure;

    const CAUSE: &str = "StartingBinary found current_exe() that contains a symlink on a non-allowed platform";

    fn bundle(root: &std::path::Path) -> std::path::PathBuf {
        let macos = root.join("Noli.app/Contents/MacOS");
        std::fs::create_dir_all(&macos).unwrap();
        std::fs::write(macos.join("noli-app"), b"").unwrap();
        macos.join("noli-app")
    }

    /// #241: `/tmp/…/Noli.app` launches through the `/tmp` symlink, which
    /// Tauri reported as an opaque "unknown path" before aborting.
    #[test]
    fn symlinked_launch_names_the_cause_and_real_bundle() {
        let root = tempfile::tempdir().unwrap();
        let real = root.path().join("real");
        bundle(&real);
        let link = root.path().join("link");
        std::os::unix::fs::symlink(&real, &link).unwrap();
        let cause = format!("{CAUSE}: {}", link.display());
        let message = resource_dir_failure(Some(&link.join("Noli.app/Contents/MacOS/noli-app")), &cause);
        assert!(message.starts_with(&format!("Noli could not locate its bundled resources: {cause}")), "{message}");
        let real_bundle = real.canonicalize().unwrap().join("Noli.app");
        assert!(
            message.ends_with(&format!("Open it from its real location instead: {}", real_bundle.display())),
            "{message}"
        );
    }

    #[test]
    fn real_launch_path_reports_only_the_cause() {
        let root = tempfile::tempdir().unwrap();
        let exe = bundle(&root.path().canonicalize().unwrap());
        let message = resource_dir_failure(Some(&exe), &"No such file or directory (os error 2)");
        assert_eq!(message, "Noli could not locate its bundled resources: No such file or directory (os error 2)");
        assert_eq!(
            resource_dir_failure(None, &"No such file or directory (os error 2)"),
            "Noli could not locate its bundled resources: No such file or directory (os error 2)"
        );
    }

    /// Runs Tauri's real resolver in a child test process started through a
    /// symlink, as the #241 certification launched the app. No window opens.
    #[cfg(target_os = "macos")]
    #[test]
    fn tauri_resolver_rejects_symlinked_launch_with_the_cause() {
        const CHILD: &str = "NOLI_TEST_SYMLINKED_LAUNCH";
        const NAME: &str = "startup_tests::tauri_resolver_rejects_symlinked_launch_with_the_cause";
        if std::env::var_os(CHILD).is_some() {
            let package = tauri::PackageInfo {
                name: "Noli".into(),
                version: semver::Version::new(0, 1, 0),
                authors: "",
                description: "",
                crate_name: "noli-app",
            };
            println!("{}", super::resource_dir(&package, &tauri::Env::default()).unwrap_err());
            return;
        }
        let root = tempfile::tempdir().unwrap();
        let exe = std::env::current_exe().unwrap().canonicalize().unwrap();
        let link = root.path().join("noli-app");
        std::os::unix::fs::symlink(&exe, &link).unwrap();
        let output = std::process::Command::new(&link)
            .args(["--exact", NAME, "--nocapture", "--test-threads=1"])
            .env(CHILD, "1")
            .output()
            .unwrap();
        let stdout = String::from_utf8_lossy(&output.stdout);
        assert!(output.status.success(), "{stdout}{}", String::from_utf8_lossy(&output.stderr));
        assert!(stdout.contains(&format!("Noli could not locate its bundled resources: {CAUSE}")), "{stdout}");
        assert!(stdout.contains(&format!("Open it from its real location instead: {}", exe.display())), "{stdout}");
    }
}
