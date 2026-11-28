//! User-selected text exports. Renderer-supplied text never chooses its path.

use std::io::Write;
use std::path::PathBuf;
use noli_ui_api::ErrorClass;
use tauri_plugin_dialog::DialogExt;
use super::{Result, error};

#[derive(serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum TextExportKind {
    Csv,
    Diagnostics,
}

#[tauri::command]
pub(crate) async fn text_file_save(
    app: tauri::AppHandle,
    window: tauri::WebviewWindow,
    kind: TextExportKind,
    text: String,
) -> Result<bool> {
    super::require_main_webview(window.label())?;
    if text.len() > 32 * 1024 * 1024 {
        return Err(error(ErrorClass::Input, "export.too_large", "Text exports cannot exceed 32 MiB."));
    }
    let (name, extension, title) = match kind {
        TextExportKind::Csv => ("table.csv", "csv", "Export table as CSV"),
        TextExportKind::Diagnostics => ("noli-diagnostics.json", "json", "Export diagnostics"),
    };
    let (sender, receiver) = tokio::sync::oneshot::channel();
    // The native dialog owns path selection and overwrite confirmation. Its
    // callback is asynchronous; no worker or shell UI thread waits on a dialog.
    app.dialog().file()
        .set_parent(&window)
        .set_title(title)
        .set_file_name(name)
        .add_filter(extension, &[extension])
        .save_file(move |path| { let _ = sender.send(path); });
    let picked = receiver.await.map_err(|_| error(ErrorClass::Internal, "export.dialog_closed", "The save dialog closed unexpectedly."))?;
    let Some(picked) = picked else { return Ok(false); };
    let destination = picked.into_path().map_err(|err| error(ErrorClass::Input, "export.invalid_path", err.to_string()))?;
    write_export(destination, text).await?;
    Ok(true)
}

async fn write_export(destination: PathBuf, text: String) -> Result<()> {
    // Staging, writing, fsync, replacement and failure cleanup all run off the
    // shell main thread and async workers. Failed writes retain the old file.
    tauri::async_runtime::spawn_blocking(move || {
        let directory = destination.parent().unwrap_or_else(|| std::path::Path::new("."));
        let mut staged = tempfile::NamedTempFile::new_in(directory)?;
        staged.write_all(text.as_bytes())?;
        staged.as_file().sync_all()?;
        staged.persist(destination).map_err(|err| err.error)?;
        Ok::<(), std::io::Error>(())
    }).await
        .map_err(|err| error(ErrorClass::Internal, "export.worker_failed", err.to_string()))?
        .map_err(|err| error(ErrorClass::Storage, "export.save_failed", format!("Could not save the export: {err}")))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn writes_exact_utf8_and_replaces_existing_file() {
        let directory = tempfile::tempdir().unwrap();
        let destination = directory.path().join("table.csv");
        let text = "Name,Value\r\nλ,\"two\nlines\"";
        write_export(destination.clone(), text.into()).await.unwrap();
        assert_eq!(std::fs::read(&destination).unwrap(), text.as_bytes());
        write_export(destination.clone(), String::new()).await.unwrap();
        assert!(std::fs::read(&destination).unwrap().is_empty());
        assert_eq!(std::fs::read_dir(directory.path()).unwrap().count(), 1);
    }

    #[tokio::test]
    async fn failed_replacement_keeps_destination_and_cleans_staging() {
        let directory = tempfile::tempdir().unwrap();
        let destination = directory.path().join("existing-directory");
        std::fs::create_dir(&destination).unwrap();
        std::fs::write(destination.join("original"), b"unchanged").unwrap();
        let error = write_export(destination.clone(), "new bytes".into()).await.unwrap_err();
        assert_eq!(error.code, "export.save_failed");
        assert_eq!(std::fs::read(destination.join("original")).unwrap(), b"unchanged");
        assert_eq!(std::fs::read_dir(directory.path()).unwrap().count(), 1);
    }
}
