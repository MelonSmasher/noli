//! Main-window recovery only: the server and its workers are not restarted.
use std::{sync::Arc, time::{Duration, Instant}};
use parking_lot::Mutex;
use tauri::Manager;
use gtk::prelude::*;
use webkit2gtk::WebViewExt;

thread_local! {
    // One reusable native dialog; hiding it after consent does not accumulate
    // hidden GTK windows across repeated renderer failures.
    static DIALOG: std::cell::RefCell<Option<gtk::MessageDialog>> = const { std::cell::RefCell::new(None) };
}

#[derive(Default)]
struct Policy {
    prompt: bool,
    diagnostic: Option<(webkit2gtk::WebProcessTerminationReason, Instant)>,
    reload_diagnostic: Option<Instant>,
}

impl Policy {
    fn terminated(&mut self, reason: webkit2gtk::WebProcessTerminationReason, now: Instant) -> (bool, bool) {
        let log = self.diagnostic.is_none_or(|(previous, at)| previous != reason || now.duration_since(at) >= Duration::from_secs(3600));
        if log { self.diagnostic = Some((reason, now)); }
        let prompt = !self.prompt;
        self.prompt = true;
        (prompt, log)
    }

    fn answered(&mut self, confirmed: bool, shutting_down: bool) -> bool {
        if !confirmed { return false; }
        self.prompt = false;
        !shutting_down
    }

    fn reload_failed(&mut self, now: Instant) -> bool {
        if self.reload_diagnostic.is_some_and(|at| now.duration_since(at) < Duration::from_secs(3600)) { return false; }
        self.reload_diagnostic = Some(now);
        true
    }
}

struct Recovery {
    handle: tauri::AppHandle,
    policy: Mutex<Policy>,
}

pub(super) fn install(app: &tauri::App) -> Result<(), String> {
    let window = app.get_webview_window("main").ok_or("Noli's main window is unavailable")?;
    let recovery = Arc::new(Recovery { handle: app.handle().clone(), policy: Mutex::new(Policy::default()) });
    let weak = Arc::downgrade(&recovery);
    // The WebKit signal owns only a weak reference, never its own WebView.
    window.with_webview(move |view| {
        view.inner().connect_web_process_terminated(move |view, reason| {
            let Some(recovery) = weak.upgrade() else { return; };
            let shutdown = recovery.handle.state::<super::Shutdown>();
            if !shutdown.renderer_terminated() { return; }
            let (prompt, log) = recovery.policy.lock().terminated(reason, Instant::now());
            if log { tracing::error!(?reason, "Noli's main WebKit renderer terminated; server and threads remain running"); }
            if !prompt { return; }
            DIALOG.with(|slot| {
                let mut slot = slot.borrow_mut();
                let dialog = slot.get_or_insert_with(|| {
                    let dialog = gtk::MessageDialog::builder()
                        .title("Noli window stopped")
                        .text("Noli's window renderer stopped. The server and threads continue running. Reload the window to reconnect. Unsaved edits held only in memory may be lost; the stopped renderer cannot save them.")
                        .message_type(gtk::MessageType::Warning)
                        .modal(true)
                        .deletable(false)
                        .destroy_with_parent(true)
                        .build();
                    if let Some(parent) = view.toplevel().and_then(|widget| widget.downcast::<gtk::Window>().ok()) {
                        dialog.set_transient_for(Some(&parent));
                    }
                    dialog.add_button("Quit Noli", gtk::ResponseType::Close);
                    dialog.add_button("Reload window", gtk::ResponseType::Accept);
                    dialog.connect_delete_event(|_, _| gtk::glib::Propagation::Stop);
                    let weak = Arc::downgrade(&recovery);
                    dialog.connect_response(move |dialog, response| {
                        // Escape and WM dismissal never imply consent and leave
                        // the native recovery choices visible.
                        if !matches!(response, gtk::ResponseType::Accept | gtk::ResponseType::Close) { return; }
                        let Some(answer) = weak.upgrade() else { return; };
                        let shutdown = answer.handle.state::<super::Shutdown>();
                        let shutting_down = shutdown.stopping.load(std::sync::atomic::Ordering::SeqCst)
                            || shutdown.stopped.load(std::sync::atomic::Ordering::SeqCst)
                            || shutdown.failed.load(std::sync::atomic::Ordering::SeqCst);
                        if !answer.policy.lock().answered(true, shutting_down) { return; }
                        dialog.hide();
                        if response == gtk::ResponseType::Close {
                            super::request_service_stop(&answer.handle);
                            return;
                        }
                        if let Some(window) = answer.handle.get_webview_window("main") {
                            if let Err(error) = window.reload() {
                                let mut policy = answer.policy.lock();
                                policy.prompt = true;
                                if policy.reload_failed(Instant::now()) {
                                    tracing::error!(%error, "Noli's main window could not reload");
                                }
                                drop(policy);
                                dialog.show_all();
                            }
                        }
                    });
                    dialog
                });
                dialog.show_all();
                dialog.present();
            });
        });
    }).map_err(|error| format!("Noli could not install renderer recovery: {error}"))?;
    app.manage(recovery);
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn coalesces_prompts_bounds_identical_logs_and_requires_reload_consent() {
        let mut policy = Policy::default();
        let now = Instant::now();
        let reason = webkit2gtk::WebProcessTerminationReason::Crashed;
        assert_eq!(policy.terminated(reason, now), (true, true));
        assert_eq!(policy.terminated(reason, now + Duration::from_secs(1)), (false, false));
        assert!(!policy.answered(false, false));
        assert_eq!(policy.terminated(reason, now + Duration::from_secs(3599)), (false, false));
        assert!(!policy.answered(true, true));
        assert_eq!(policy.terminated(reason, now + Duration::from_secs(3600)), (true, true));
        assert!(policy.answered(true, false));
    }
}
