//! Audible media belongs to a separate, nonpersistent WebView, never the
//! conversation WebContent process. The shell forwards bounded control/status
//! messages; it does not wait for media initialization or network buffering.
use parking_lot::Mutex;
use serde::{Deserialize, Serialize};
use tauri::{Emitter, Manager};
#[cfg(target_os = "linux")]
use webkit2gtk::WebViewExt;

const PLAYER: &str = "radio-playback";
const EVENT: &str = "noli://radio-playback";

#[derive(Debug, Default)]
pub struct PlaybackState {
    playback: Mutex<Playback>,
    ready: tokio::sync::Notify,
    context: Mutex<Option<PlayerContext>>,
}
#[derive(Debug, Default)]
struct Playback { owner: Option<Owner>, ready: bool, needs_reset: bool, recreating: bool }
#[derive(Debug, Clone)]
struct Owner { window: String, id: String, revision: u64, live: bool }

#[derive(Debug)]
struct PlayerContext {
    #[cfg(target_os = "linux")]
    directory: tempfile::TempDir,
}
impl PlayerContext {
    fn new() -> std::io::Result<Self> {
        Ok(Self {
            #[cfg(target_os = "linux")]
            directory: tempfile::tempdir()?,
        })
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "action", rename_all = "camelCase")]
pub enum Control {
    Start { url: String, volume: f64 },
    Resume,
    Stop,
    Volume { volume: f64 },
}
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PlaybackEvent { pub id: String, pub revision: u64, pub status: String }

pub fn setup(app: &tauri::App) -> tauri::Result<()> {
    let context = PlayerContext::new()?;
    build_player(app.handle(), &context)?;
    *app.state::<PlaybackState>().context.lock() = Some(context);
    Ok(())
}

fn build_player(app: &tauri::AppHandle, _context: &PlayerContext) -> tauri::Result<()> {
    let builder = tauri::WebviewWindowBuilder::new(app, PLAYER, tauri::WebviewUrl::App("radio-player.html".into()))
        .title("Noli radio playback")
        .inner_size(1.0, 1.0)
        .visible(false)
        .focused(false)
        .skip_taskbar(true)
        .incognito(true)
        .background_throttling(tauri::utils::config::BackgroundThrottlingPolicy::Disabled);
    // Tauri deduplicates Linux custom protocols by data-directory context key,
    // while Wry creates a separate ephemeral context for incognito WebViews.
    // A distinct key ensures the player receives its own asset/IPC protocols.
    // Keep the unused backing directory disposable; the actual view is ephemeral.
    #[cfg(target_os = "linux")]
    let builder = builder.data_directory(_context.directory.path().to_path_buf());
    builder.build()?;
    Ok(())
}

async fn recreate_player(app: &tauri::AppHandle) -> Result<(), String> {
    if let Some(player) = app.get_webview_window(PLAYER) {
        let (sender, receiver) = tokio::sync::oneshot::channel();
        let sender = Mutex::new(Some(sender));
        player.on_window_event(move |event| {
            if matches!(event, tauri::WindowEvent::Destroyed) {
                if let Some(sender) = sender.lock().take() { let _ = sender.send(()); }
            }
        });
        player.destroy().map_err(|error| error.to_string())?;
        tokio::time::timeout(std::time::Duration::from_secs(3), receiver).await
            .map_err(|_| "Radio playback context did not close.".to_string())?
            .map_err(|_| "Radio playback context close was cancelled.".to_string())?;
    }
    // Temp-directory creation/removal belongs off the UI and async workers.
    let context = tauri::async_runtime::spawn_blocking(PlayerContext::new).await
        .map_err(|error| error.to_string())?.map_err(|error| error.to_string())?;
    let (sender, receiver) = tokio::sync::oneshot::channel();
    let handle = app.clone();
    app.run_on_main_thread(move || {
        let result = build_player(&handle, &context).map_err(|error| error.to_string());
        let retired = if result.is_ok() {
            handle.state::<PlaybackState>().context.lock().replace(context)
        } else { Some(context) };
        tauri::async_runtime::spawn_blocking(move || drop(retired));
        let _ = sender.send(result);
    }).map_err(|error| error.to_string())?;
    receiver.await.map_err(|_| "Radio playback context creation was cancelled.".to_string())?
}

fn stop_stalled_player(app: &tauri::AppHandle) -> tauri::Result<()> {
    if let Some(player) = app.get_webview_window(PLAYER) {
        // The nonpersistent player has its own WebContent process. A queued
        // JavaScript shutdown cannot stop a process stuck inside audio startup.
        #[cfg(target_os = "linux")]
        player.with_webview(|view| view.inner().terminate_web_process())?;
        #[cfg(not(target_os = "linux"))]
        player.eval("window.noliRadioShutdown()")?;
    }
    Ok(())
}

#[tauri::command]
pub async fn radio_playback_control(
    window: tauri::WebviewWindow,
    state: tauri::State<'_, PlaybackState>,
    id: String,
    revision: u64,
    control: Control,
) -> Result<(), String> {
    if window.label() == PLAYER || id.is_empty() || id.len() > 128 {
        return Err("Invalid radio playback owner.".into());
    }
    if let Control::Start { url, volume } = &control {
        let parsed = reqwest::Url::parse(url).map_err(|_| "Invalid radio URL.")?;
        if parsed.scheme() != "https" || parsed.host_str().is_none() || !parsed.username().is_empty() || parsed.password().is_some() {
            return Err("Radio streams require HTTPS without credentials.".into());
        }
        if !volume.is_finite() || !(0.0..=1.0).contains(volume) { return Err("Invalid radio volume.".into()); }
    }
    if let Control::Volume { volume } = &control {
        if !volume.is_finite() || !(0.0..=1.0).contains(volume) { return Err("Invalid radio volume.".into()); }
    }
    let reset = {
        let mut playback = state.playback.lock();
        let reset = matches!(control, Control::Start { .. }) && playback.needs_reset && !playback.recreating;
        if reset { playback.recreating = true; playback.ready = false; }
        reset
    };
    if reset {
        let result = recreate_player(window.app_handle()).await;
        let mut playback = state.playback.lock();
        playback.recreating = false;
        playback.needs_reset = result.is_err();
        result?;
    }
    tokio::time::timeout(std::time::Duration::from_secs(10), async {
        loop {
            let notified = state.ready.notified();
            tokio::pin!(notified);
            notified.as_mut().enable();
            if state.playback.lock().ready { break; }
            notified.await;
        }
    }).await.map_err(|_| "Radio playback page did not become ready.")?;
    let mut playback = state.playback.lock();
    let owner = &mut playback.owner;
    if matches!(control, Control::Start { .. }) {
        if let Some(previous) = owner.as_ref() {
            if previous.window != window.label() || previous.id != id {
                window.app_handle().emit_to(&previous.window, EVENT, PlaybackEvent {
                    id: previous.id.clone(), revision: previous.revision, status: "elsewhere".into(),
                }).map_err(|e| e.to_string())?;
            } else if revision <= previous.revision { return Ok(()); }
        }
        *owner = Some(Owner { window: window.label().into(), id: id.clone(), revision, live: false });
    } else {
        let Some(current) = owner.as_mut() else { return Ok(()); };
        if current.window != window.label() || current.id != id || revision < current.revision { return Ok(()); }
        current.revision = revision;
        if matches!(control, Control::Resume | Control::Stop) { current.live = false; }
    }
    // No user text is interpolated into JavaScript. Serialize the typed envelope.
    let envelope = serde_json::json!({ "id": id, "revision": revision, "control": control });
    let script = format!("window.noliRadioControl({envelope})");
    window.app_handle().get_webview_window(PLAYER).ok_or("Radio playback window is unavailable.")?
        .eval(script).map_err(|e| e.to_string())
}

#[tauri::command]
pub async fn radio_playback_status(
    window: tauri::WebviewWindow,
    state: tauri::State<'_, PlaybackState>,
    mut event: PlaybackEvent,
) -> Result<(), String> {
    if window.label() != PLAYER { return Err("Invalid radio status sender.".into()); }
    if !matches!(event.status.as_str(), "live" | "paused" | "connecting" | "error") { return Err("Invalid radio status.".into()); }
    if event.status == "error" && crate::radio_output::unavailable().await { event.status = "audio-unavailable".into(); }
    let target = {
        let mut playback = state.playback.lock();
        if let Some(owner) = playback.owner.as_mut().filter(|owner| event.id == owner.id && event.revision == owner.revision) {
            owner.live = event.status == "live";
            let target = owner.window.clone();
            if event.status == "audio-unavailable" { playback.needs_reset = true; }
            Some(target)
        } else { None }
    };
    if target.is_some() && event.status == "audio-unavailable" { stop_stalled_player(window.app_handle()).map_err(|error| error.to_string())?; }
    if let Some(target) = target { window.app_handle().emit_to(target, EVENT, event).map_err(|error| error.to_string())?; }
    Ok(())
}

pub fn close_owner(app: &tauri::AppHandle, label: &str) {
    let state = app.state::<PlaybackState>();
    let mut playback = state.playback.lock();
    if playback.owner.as_ref().is_some_and(|owner| owner.window == label) {
        if let Some(player) = app.get_webview_window(PLAYER) {
            let _ = player.eval("window.noliRadioShutdown()");
        }
        playback.owner = None;
    }
}

#[tauri::command]
pub async fn radio_playback_ready(window: tauri::WebviewWindow, state: tauri::State<'_, PlaybackState>) -> Result<(), String> {
    if window.label() != PLAYER { return Err("Invalid radio readiness sender.".into()); }
    state.playback.lock().ready = true;
    state.ready.notify_waiters();
    Ok(())
}

/// The main WebView owns this deadline: a stalled hidden media process cannot
/// reliably deliver its own timer or error event when its output server is gone.
#[tauri::command]
pub async fn radio_playback_timeout(
    window: tauri::WebviewWindow,
    state: tauri::State<'_, PlaybackState>,
    id: String,
    revision: u64,
) -> Result<Option<String>, String> {
    if window.label() == PLAYER { return Err("Invalid radio timeout sender.".into()); }
    {
        let playback = state.playback.lock();
        if !playback.owner.as_ref().is_some_and(|owner| owner.window == window.label() && owner.id == id && owner.revision == revision && !owner.live) { return Ok(None); }
    }
    let unavailable = crate::radio_output::unavailable().await;
    {
        let mut playback = state.playback.lock();
        if !playback.owner.as_ref().is_some_and(|owner| owner.window == window.label() && owner.id == id && owner.revision == revision && !owner.live) { return Ok(None); }
        playback.owner = None;
        playback.needs_reset = true;
    }
    stop_stalled_player(window.app_handle()).map_err(|error| error.to_string())?;
    Ok(Some(if unavailable { "audio-unavailable" } else { "error" }.into()))
}
