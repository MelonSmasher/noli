//! Compiled only with `--features qualification`. No listener or instrumentation
//! exists in ordinary packages. The owner-only Unix socket never accepts network
//! traffic; only a private disposable data directory can enable it.
use std::{collections::VecDeque, io::{BufRead, BufReader, Read, Write}, os::unix::{fs::PermissionsExt, net::UnixListener}, path::PathBuf, sync::{Arc, LazyLock, mpsc}, time::{Duration, Instant}};
use parking_lot::Mutex;
use serde_json::{Value, json};
use tauri::{Listener, Manager, Runtime};

const LIMIT: usize = 64 * 1024;
#[derive(Default)]
struct Pending(Mutex<Option<(u64, mpsc::SyncSender<Value>)>>);

const SAMPLE_LIMIT: usize = 8192;
struct ShellSamples { dispatch: VecDeque<f64>, commands: VecDeque<f64>, dropped: usize }
impl ShellSamples {
    fn new() -> Self { Self { dispatch: VecDeque::with_capacity(SAMPLE_LIMIT), commands: VecDeque::with_capacity(SAMPLE_LIMIT), dropped: 0 } }
    fn push(&mut self, ms: f64, command: bool) {
        let samples = if command { &mut self.commands } else { &mut self.dispatch };
        if samples.len() == SAMPLE_LIMIT { samples.pop_front(); self.dropped += 1; }
        samples.push_back(ms);
    }
}
static SHELL_SAMPLES: LazyLock<Mutex<Option<ShellSamples>>> = LazyLock::new(|| Mutex::new(None));

/// Measures only the synchronous portion of native invoke dispatch.
pub fn time_commands<R: Runtime>(handler: impl Fn(tauri::ipc::Invoke<R>) -> bool + Send + Sync + 'static) -> impl Fn(tauri::ipc::Invoke<R>) -> bool + Send + Sync + 'static {
    move |invoke| {
        let started = Instant::now();
        let accepted = handler(invoke);
        if let Some(samples) = SHELL_SAMPLES.lock().as_mut() { samples.push(started.elapsed().as_secs_f64() * 1000.0, true); }
        accepted
    }
}


pub fn plugin<R: Runtime>() -> tauri::plugin::TauriPlugin<R> {
    tauri::plugin::Builder::new("noli-qualification")
        .setup(|app, _| {
            let Some(root) = std::env::var_os("NOLI_QUALIFICATION_DIR").map(PathBuf::from) else { return Ok(()); };
            let pending = Arc::new(Pending::default());
            let replies = Arc::clone(&pending);
            let token = uuid::Uuid::now_v7().to_string();
            let reply_token = token.clone();
            // Reuse the main WebView's existing event capability: do not add a
            // production invoke command or broaden its capability manifest.
            app.listen("noli-qualification-reply", move |event| {
                if event.payload().len() > 4 * 1024 * 1024 { return; }
                let Ok(mut value) = serde_json::from_str::<Value>(event.payload()) else { return; };
                if value.get("token").and_then(Value::as_str) != Some(reply_token.as_str()) { return; }
                let sender = {
                    let mut pending = replies.0.lock();
                    if pending.as_ref().is_none_or(|(id, _)| Some(*id) != value.get("id").and_then(Value::as_u64)) { return; }
                    pending.take().map(|(_, sender)| sender)
                };
                if let Some(sender) = sender { let _ = sender.try_send(value.get_mut("value").map(Value::take).unwrap_or(Value::Null)); }
            });
            let handle = app.clone();
            std::thread::Builder::new().name("qualification-control".into()).spawn(move || {
                // Setup filesystem work belongs to this dedicated thread too.
                let setup = || -> std::io::Result<UnixListener> {
                    let root = root.canonicalize()?;
                    let data = std::env::var_os("NOLI_DATA_DIR").map(PathBuf::from).ok_or_else(||std::io::Error::other("Qualification requires disposable NOLI_DATA_DIR"))?.canonicalize()?;
                    if root.metadata()?.permissions().mode() & 0o077 != 0 || data == root || !data.starts_with(&root)
                        || noli_platform::fs::read_to_string(root.join("disposable"))? != "noli-qualification-v1\n" {
                        return Err(std::io::Error::other("Qualification requires owner-only marked scratch root and nested data"));
                    }
                    UnixListener::bind(root.join("webview.sock"))
                };
                let listener = match setup() { Ok(listener) => listener, Err(error) => { tracing::error!(%error, "qualification control rejected startup"); return; } };
                *SHELL_SAMPLES.lock() = Some(ShellSamples::new());
                let clock = handle.clone();
                if std::thread::Builder::new().name("qualification-main-clock".into()).spawn(move || {
                    let interval = Duration::from_millis(50);
                    let mut next = Instant::now();
                    let (sender, receiver) = mpsc::sync_channel(1);
                    loop {
                        if let Some(delay) = next.checked_duration_since(Instant::now()) { std::thread::sleep(delay); }
                        let started = Instant::now();
                        let reply = sender.clone();
                        if clock.run_on_main_thread(move || { let _ = reply.try_send(started.elapsed().as_secs_f64() * 1000.0); }).is_err() { break; }
                        let (ms, timed_out) = match receiver.recv_timeout(Duration::from_secs(10)) { Ok(ms) => (ms, false), Err(_) => (10_000.0, true) };
                        if let Some(samples) = SHELL_SAMPLES.lock().as_mut() { samples.push(ms, false); }
                        if timed_out { break; }
                        next += interval;
                        if next < Instant::now() { next = Instant::now() + interval; }
                    }
                }).is_err() { tracing::error!("qualification main-thread clock could not start"); return; }
                let mut io = match crate::qualification_io::Controller::new(&root) { Ok(io) => io, Err(error) => { tracing::error!(%error, "qualification I/O controller rejected startup"); return; } };
                let mut id = 0u64;
                for stream in listener.incoming() {
                    let Ok(mut stream) = stream else { break; };
                    let _ = stream.set_read_timeout(Some(Duration::from_secs(5)));
                    let _ = stream.set_write_timeout(Some(Duration::from_secs(5)));
                    let mut bytes = Vec::new();
                    let read = BufReader::new(&stream).take((LIMIT + 1) as u64).read_until(b'\n', &mut bytes);
                    if read.is_err() || bytes.len() > LIMIT || !bytes.ends_with(b"\n") { continue; }
                    let request = serde_json::from_slice::<Value>(&bytes);
                    let result = match request {
                        #[cfg(target_os = "linux")]
                        Ok(request) if request.get("operation").and_then(Value::as_str) == Some("renderer") => {
                            use webkit2gtk::WebViewExt;
                            let action = request.get("action").and_then(Value::as_str).unwrap_or("status");
                            if !matches!(action, "status" | "terminate") {
                                json!({"error":"Expected renderer status or terminate"})
                            } else {
                                let terminate = action == "terminate";
                                let (sender, receiver) = mpsc::sync_channel(1);
                                let dispatched = handle.get_webview_window("main").ok_or_else(||"Main WebView unavailable".to_string()).and_then(|window| {
                                    window.with_webview(move |view| {
                                        let responsive = view.inner().is_web_process_responsive();
                                        if terminate { view.inner().terminate_web_process(); }
                                        // WebKitGTK's supported public API exposes no process ID.
                                        let _ = sender.try_send(json!({"pid":null,"responsive":responsive,"terminated":terminate}));
                                    }).map_err(|error|error.to_string())
                                });
                                match dispatched {
                                    Ok(()) => receiver.recv_timeout(Duration::from_secs(10)).unwrap_or_else(|_|json!({"error":"Native renderer control deadline"})),
                                    Err(error) => json!({"error":error}),
                                }
                            }
                        }
                        Ok(request) if request.get("operation").and_then(Value::as_str) == Some("foreground") => {
                            let result = handle.get_webview_window("main").ok_or_else(||"Main WebView unavailable".to_string()).and_then(|window| {
                                window.show().map_err(|error|error.to_string())?;
                                window.unminimize().map_err(|error|error.to_string())?;
                                window.set_focus().map_err(|error|error.to_string())
                            });
                            result.map(|_|json!({"foreground":true})).unwrap_or_else(|error|json!({"error":error}))
                        }
                        Ok(request) if request.get("operation").and_then(Value::as_str) == Some("io_start") => {
                            io.start(request.get("bytes").and_then(Value::as_u64).unwrap_or(1 << 20), request.get("seed").and_then(Value::as_u64).unwrap_or(1) as u8).unwrap_or_else(|error|json!({"error":error}))
                        }
                        Ok(request) if request.get("operation").and_then(Value::as_str) == Some("io_status") => io.status(),
                        Ok(request) if request.get("operation").and_then(Value::as_str) == Some("io_release") => io.release(request.get("id").and_then(Value::as_u64).unwrap_or(0)).unwrap_or_else(|error|json!({"error":error})),
                        Ok(request) if request.get("operation").and_then(Value::as_str) == Some("io_cancel") => io.cancel(request.get("id").and_then(Value::as_u64).unwrap_or(0)).unwrap_or_else(|error|json!({"error":error})),
                        Ok(request) if request.get("operation").and_then(Value::as_str) == Some("dictation") => {
                            if let Some(state) = handle.try_state::<crate::dictation::DictationState>() {
                                tauri::async_runtime::block_on(state.qualification_operation(request.get("action").and_then(Value::as_str).unwrap_or("status"), request.get("recordingId").and_then(Value::as_str).map(str::to_owned), request.get("audioPath").and_then(Value::as_str).map(PathBuf::from), request.get("modelId").and_then(Value::as_str).map(str::to_owned))).unwrap_or_else(|error|json!({"error":error}))
                            } else { json!({"error":"Dictation state is not ready"}) }
                        }
                        Ok(request) if request.get("operation").and_then(Value::as_str) == Some("queue") => {
                            handle.try_state::<Arc<noli_client::Pool>>().and_then(|pool| pool.delivery("main"))
                                .map(|stats| json!({"pendingBytes":stats.pending_bytes,"unackedBytes":stats.unacked_bytes,"oldestMs":stats.oldest.map(|age|age.as_secs_f64()*1000.0),"folded":stats.folded}))
                                .unwrap_or_else(||json!({"error":"Native Pool is not ready"}))
                        }
                        Ok(request) if request.get("operation").and_then(Value::as_str) == Some("shell_samples") => {
                            let mut guard = SHELL_SAMPLES.lock();
                            let samples = guard.as_mut().unwrap();
                            let result = json!({"dispatchMs":samples.dispatch,"commandMs":samples.commands,"dropped":samples.dropped,"intervalMs":50});
                            if request.get("reset").and_then(Value::as_bool) == Some(true) { samples.dispatch.clear(); samples.commands.clear(); samples.dropped = 0; }
                            result
                        }
                        Ok(request) if request.get("operation").and_then(Value::as_str) == Some("main_thread") => {
                            let (sender, receiver) = mpsc::sync_channel(1);
                            let started = Instant::now();
                            match handle.run_on_main_thread(move || { let _ = sender.try_send(started.elapsed().as_secs_f64()*1000.0); }) {
                                Ok(()) => receiver.recv_timeout(Duration::from_secs(10)).map(|ms|json!({"dispatchMs":ms})).unwrap_or_else(|_|json!({"error":"Shell main-thread deadline"})),
                                Err(error) => json!({"error":error.to_string()}),
                            }
                        }
                        Ok(request) => {
                            if let Some(script) = request.get("script").and_then(Value::as_str) {
                                id += 1;
                                let (sender, receiver) = mpsc::sync_channel(1);
                                *pending.0.lock() = Some((id, sender));
                                let source = format!("(async()=>{{let value;try{{value={{ok:true,value:await(async()=>{{{script}}})()}}}}catch(error){{value={{ok:false,error:String(error)}}}}await window.__TAURI_INTERNALS__.invoke('plugin:event|emit',{{event:'noli-qualification-reply',payload:{{token:{},id:{id},value}}}})}})()", serde_json::to_string(&token).unwrap());
                                match handle.get_webview_window("main").ok_or_else(||"Main WebView unavailable".to_string()).and_then(|window|window.eval(source).map_err(|error|error.to_string())) {
                                    Ok(()) => receiver.recv_timeout(Duration::from_secs(15)).unwrap_or_else(|_|json!({"error":"WebView measurement deadline"})),
                                    Err(error) => json!({"error":error}),
                                }
                            } else { json!({"error":"Expected script or supported operation"}) }
                        }
                        Err(error) => json!({"error":error.to_string()}),
                    };
                    *pending.0.lock() = None;
                    if let Ok(bytes) = serde_json::to_vec(&result) { if bytes.len() <= 4 * 1024 * 1024 { let _ = stream.write_all(&bytes); let _ = stream.write_all(b"\n"); } }
                }
            })?;
            Ok(())
        }).build()
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn shell_samples_bound_both_buffers_and_report_loss() {
        let mut samples = ShellSamples::new();
        for value in 0..SAMPLE_LIMIT + 2 { samples.push(value as f64, false); samples.push(value as f64, true); }
        assert_eq!(samples.dispatch.len(), SAMPLE_LIMIT);
        assert_eq!(samples.commands.len(), SAMPLE_LIMIT);
        assert_eq!(samples.dropped, 4);
        assert_eq!(samples.dispatch.front(), Some(&2.0));
        assert_eq!(samples.commands.back(), Some(&((SAMPLE_LIMIT + 1) as f64)));
    }
}
