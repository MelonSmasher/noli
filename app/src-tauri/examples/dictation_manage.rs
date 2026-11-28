//! Explicit network/model-management smoke; isolated temporary storage, no microphone.
use noli_app_lib::dictation::DictationState;
use std::{
    thread,
    time::{Duration, Instant},
};

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let directory = tempfile::tempdir()?;
    let app = tauri::Builder::default().build(tauri::generate_context!(test = true))?;
    let state = DictationState::new(Some(app.handle().clone()), directory.path().to_owned())?;
    tauri::async_runtime::block_on(async {
        state
            .configure(Some(true), Some("moonshine-tiny".into()), None)
            .await?;
        let deadline = Instant::now() + Duration::from_secs(600);
        loop {
            let status = state.status();
            if let Some(error) = status.error {
                return Err(error);
            }
            if status.active_model.as_deref() == Some("moonshine-tiny") {
                break;
            }
            if Instant::now() >= deadline {
                return Err("Model activation timed out".into());
            }
            thread::sleep(Duration::from_millis(100));
        }
        let path = directory.path().join("dictation/moonshine-tiny.gguf");
        if !path.is_file() {
            return Err("Downloaded model was not installed".into());
        }
        state
            .configure(None, Some("whisper-large-v3".into()), None)
            .await?;
        if state.status().download.is_none() {
            return Err("Missing replacement did not auto-download".into());
        }
        if state.status().active_model.as_deref() != Some("moonshine-tiny") {
            return Err("Replacement removed working model before ready".into());
        }
        // Disabling synchronously waits for cancellation cleanup of the partial artifact.
        state.configure(Some(false), None, None).await?;
        if state.status().download.is_some() {
            return Err("Disable did not cancel download".into());
        }
        let entries: Vec<_> = std::fs::read_dir(directory.path().join("dictation"))
            .map_err(|e| e.to_string())?
            .collect();
        if entries.len() != 2 {
            return Err("Download cancellation left a partial artifact".into());
        }
        state
            .configure(Some(true), Some("moonshine-tiny".into()), None)
            .await?;
        let deleted = state.delete("moonshine-tiny".into()).await?;
        if deleted.enabled
            || deleted.selected_model.is_some()
            || deleted.active_model.is_some()
            || deleted.download.is_some()
            || path.exists()
        {
            return Err("Active deletion did not disable and clear selection/storage".into());
        }
        let preferences: serde_json::Value = serde_json::from_slice(
            &std::fs::read(directory.path().join("dictation/settings.json"))
                .map_err(|e| e.to_string())?,
        )
        .map_err(|e| e.to_string())?;
        if preferences["enabled"] != false || !preferences["selected_model"].is_null() {
            return Err("Deletion was not persisted".into());
        }
        Ok::<(), String>(())
    })?;
    state.shutdown();
    // No app event loop, audio device or microphone permission is required.
    println!("Native download, activation, replacement cancellation and active deletion passed.");
    Ok(())
}
