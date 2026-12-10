//! Downloads owned conversation attachments through the authenticated client pool.

use std::collections::HashMap;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use base64::Engine;
use noli_client::{ClientCall, Pool};
use noli_ui_api::{ErrorClass, UiCommand, UiCommandResult};
use parking_lot::Mutex;
use tauri_plugin_dialog::DialogExt;

use super::{Result, error};

const CHUNK_SIZE: usize = 256 * 1024;
const MAX_SIZE: u64 = 100 * 1024 * 1024;
const MAX_ENCODED_SIZE: usize = CHUNK_SIZE.div_ceil(3) * 4;

#[derive(Debug, Default)]
pub(crate) struct AttachmentState {
    jobs: Mutex<HashMap<String, Arc<Download>>>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Phase {
    Active,
    Cancelled,
    Saved,
}

#[derive(Debug)]
struct Download {
    phase: Mutex<Phase>,
    cancel: tokio::sync::watch::Sender<bool>,
    #[cfg(all(feature = "qualification", unix))]
    qualification_gate: Option<Arc<crate::qualification_io::WriteGate>>,
}

impl Download {
    fn new() -> Arc<Self> {
        let (cancel, _) = tokio::sync::watch::channel(false);
        Arc::new(Self {
            phase: Mutex::new(Phase::Active), cancel,
            #[cfg(all(feature = "qualification", unix))]
            qualification_gate: None,
        })
    }

    fn cancel(&self) -> bool {
        let mut phase = self.phase.lock();
        if *phase == Phase::Saved { return false; }
        *phase = Phase::Cancelled;
        self.cancel.send_replace(true);
        true
    }

    fn cancelled(&self) -> bool {
        *self.phase.lock() == Phase::Cancelled
    }
}

struct Pending<'a> {
    state: &'a AttachmentState,
    id: String,
}

impl Drop for Pending<'_> {
    fn drop(&mut self) {
        self.state.jobs.lock().remove(&self.id);
    }
}

/// Async so that it never waits on the native UI thread: cancellation shares
/// `Download::phase` with the final rename, which can stall on slow storage.
#[tauri::command]
pub(crate) async fn attachment_cancel(
    window: tauri::WebviewWindow,
    state: tauri::State<'_, AttachmentState>,
    request_id: String,
) -> Result<bool> {
    super::require_main_webview(window.label())?;
    let job = state.jobs.lock().get(&request_id).cloned();
    Ok(job.is_some_and(|job| job.cancel()))
}

#[tauri::command]
pub(crate) async fn attachment_save(
    app: tauri::AppHandle,
    window: tauri::WebviewWindow,
    pool: tauri::State<'_, Arc<Pool>>,
    state: tauri::State<'_, AttachmentState>,
    machine_id: String,
    thread_id: String,
    attachment_id: String,
    name: String,
    size: u64,
    request_id: String,
) -> Result<bool> {
    super::require_main_webview(window.label())?;
    if size > MAX_SIZE {
        return Err(error(ErrorClass::Input, "attachment.too_large", "Attachments cannot exceed 100 MiB."));
    }
    let job = Download::new();
    {
        let mut jobs = state.jobs.lock();
        if jobs.contains_key(&request_id) {
            return Err(error(ErrorClass::Conflict, "attachment.download_active", "This download is already active."));
        }
        jobs.insert(request_id.clone(), Arc::clone(&job));
    }
    let _pending = Pending { state: &state, id: request_id };
    let mut cancellation = job.cancel.subscribe();
    if job.cancelled() { return Ok(false); }
    let (sender, receiver) = tokio::sync::oneshot::channel();
    // The native Save As dialog supplies overwrite confirmation. The suggested
    // name is never used as a destination path; only the user's selection is.
    app.dialog().file()
        .set_parent(&window)
        .set_title("Save attachment")
        .set_file_name(suggested_name(&name))
        .save_file(move |path| { let _ = sender.send(path); });
    let picked = tokio::select! {
        biased;
        _ = cancellation.changed() => return Ok(false),
        picked = receiver => picked.map_err(|_| error(ErrorClass::Internal, "attachment.dialog_closed", "The save dialog closed unexpectedly."))?,
    };
    if job.cancelled() { return Ok(false); }
    let Some(picked) = picked else { return Ok(false); };
    let destination = picked.into_path()
        .map_err(|err| error(ErrorClass::Input, "attachment.invalid_path", err.to_string()))?;
    let pool = super::pool(&pool);
    save_to_path(destination, size, job, |offset| {
        let pool = &pool;
        let machine_id = &machine_id;
        let thread_id = thread_id.clone();
        let attachment_id = attachment_id.clone();
        async move {
            match pool.call(machine_id, ClientCall {
                command: UiCommand::AttachmentsRead { thread_id, attachment_id, offset },
                expected: None,
            }).await? {
                UiCommandResult::AttachmentsRead(chunk) => Ok((chunk.data, chunk.offset, chunk.total)),
                _ => Err(error(ErrorClass::Internal, "attachment.result_mismatch", "The server returned an unexpected attachment response.")),
            }
        }
    }).await
}

fn suggested_name(name: &str) -> &str {
    let name = name.rsplit(['/', '\\']).next().unwrap_or_default();
    if name.is_empty() || matches!(name, "." | "..") || name.chars().any(char::is_control) {
        "attachment"
    } else {
        name
    }
}

fn storage_error(err: impl std::fmt::Display) -> noli_ui_api::UiError {
    error(ErrorClass::Storage, "attachment.save_failed", format!("Could not save the attachment: {err}"))
}

fn invalid_chunk() -> noli_ui_api::UiError {
    error(ErrorClass::Transport, "attachment.invalid_chunk", "The attachment download was incomplete or invalid. No destination file was changed.")
}

async fn blocking<T: Send + 'static>(operation: impl FnOnce() -> Result<T> + Send + 'static) -> Result<T> {
    tauri::async_runtime::spawn_blocking(operation).await
        .map_err(|err| error(ErrorClass::Internal, "attachment.worker_failed", err.to_string()))?
}

async fn save_to_path<F, Fut>(destination: PathBuf, size: u64, job: Arc<Download>, mut read: F) -> Result<bool>
where
    F: FnMut(u64) -> Fut,
    Fut: Future<Output = Result<(String, u64, u64)>>,
{
    let directory = destination.parent().unwrap_or_else(|| Path::new("."));
    let directory = directory.to_owned();
    // Same-directory staging makes the final replacement atomic. Tempfile drops
    // remove all partial bytes on cancellation, malformed chunks or I/O errors.
    let mut staged = blocking(move || tempfile::NamedTempFile::new_in(directory).map_err(storage_error)).await?;
    let mut offset = 0_u64;
    let mut cancellation = job.cancel.subscribe();
    loop {
        if job.cancelled() { return Ok(false); }
        let (encoded, returned_offset, total) = tokio::select! {
            biased;
            _ = cancellation.changed() => return Ok(false),
            chunk = read(offset) => chunk?,
        };
        if returned_offset != offset || total != size || total > MAX_SIZE || encoded.len() > MAX_ENCODED_SIZE {
            return Err(invalid_chunk());
        }
        let bytes = base64::engine::general_purpose::STANDARD.decode(&encoded).map_err(|_| invalid_chunk())?;
        let next = offset.checked_add(bytes.len() as u64).ok_or_else(invalid_chunk)?;
        if bytes.len() > CHUNK_SIZE || next > total || (bytes.is_empty() && next != total) {
            return Err(invalid_chunk());
        }
        if job.cancelled() { return Ok(false); }
        staged = blocking(move || {
            staged.write_all(&bytes).map_err(storage_error)?;
            Ok(staged)
        }).await?;
        offset = next;
        if offset == total { break; }
    }
    blocking(move || {
        // Qualification holds the real attachment commit after chunk writes,
        // before durability and before taking the cancellation/rename lock.
        #[cfg(all(feature = "qualification", unix))]
        if let Some(gate) = &job.qualification_gate { gate.wait().map_err(storage_error)?; }
        staged.as_file().sync_all().map_err(storage_error)?;
        // Serialize cancellation with the one atomic commit: a successful
        // cancel can never be followed by replacement of the selected file.
        let mut phase = job.phase.lock();
        if *phase == Phase::Cancelled { return Ok(false); }
        staged.persist(destination).map_err(storage_error)?;
        *phase = Phase::Saved;
        Ok(true)
    }).await
}

/// Only the private qualification controller can bypass the Save As dialog.
/// It supplies fixture bytes, but uses the production staging/commit path.
#[cfg(all(feature = "qualification", unix))]
pub(crate) struct QualificationDownload(Arc<Download>);

#[cfg(all(feature = "qualification", unix))]
impl QualificationDownload {
    pub(crate) fn new(gate: Arc<crate::qualification_io::WriteGate>) -> Self {
        let (cancel, _) = tokio::sync::watch::channel(false);
        Self(Arc::new(Download { phase: Mutex::new(Phase::Active), cancel, qualification_gate: Some(gate) }))
    }

    pub(crate) fn cancel(&self) -> bool { self.0.cancel() }

    pub(crate) async fn save(&self, destination: PathBuf, size: u64, seed: u8) -> Result<bool> {
        save_to_path(destination, size, Arc::clone(&self.0), move |offset| {
            let length = (size - offset).min(CHUNK_SIZE as u64) as usize;
            let bytes = crate::qualification_io::fixture_chunk(offset, length, seed);
            std::future::ready(Ok((base64::engine::general_purpose::STANDARD.encode(bytes), offset, size)))
        }).await
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use base64::engine::general_purpose::STANDARD;

    #[tokio::test]
    async fn writes_exact_binary_chunks_and_empty_files() {
        let directory = tempfile::tempdir().unwrap();
        let destination = directory.path().join("download");
        let bytes: Vec<u8> = (0..CHUNK_SIZE + 73).map(|i| i as u8).collect();
        let saved = save_to_path(destination.clone(), bytes.len() as u64, Download::new(), |offset| {
            let end = (offset as usize + CHUNK_SIZE).min(bytes.len());
            std::future::ready(Ok((STANDARD.encode(&bytes[offset as usize..end]), offset, bytes.len() as u64)))
        }).await.unwrap();
        assert!(saved);
        assert_eq!(std::fs::read(&destination).unwrap(), bytes);
        assert!(save_to_path(destination.clone(), 0, Download::new(), |offset| {
            std::future::ready(Ok((String::new(), offset, 0)))
        }).await.unwrap());
        assert!(std::fs::read(destination).unwrap().is_empty());
    }

    #[tokio::test]
    async fn invalid_chunks_leave_existing_destination_and_no_staging_files() {
        let directory = tempfile::tempdir().unwrap();
        let destination = directory.path().join("download");
        std::fs::write(&destination, b"original").unwrap();
        for (encoded, returned_offset, total) in [
            (STANDARD.encode(b"new"), 1, 3),
            (STANDARD.encode(b"new"), 0, 4),
            ("!invalid!".into(), 0, 3),
            (String::new(), 0, 3),
            (STANDARD.encode(b"too long"), 0, 3),
            (STANDARD.encode(vec![0; CHUNK_SIZE + 1]), 0, 3),
        ] {
            assert!(save_to_path(destination.clone(), 3, Download::new(), |_| {
                std::future::ready(Ok((encoded.clone(), returned_offset, total)))
            }).await.is_err());
            assert_eq!(std::fs::read(&destination).unwrap(), b"original");
            assert_eq!(std::fs::read_dir(directory.path()).unwrap().count(), 1);
        }
        let oversized = vec![0; CHUNK_SIZE + 1];
        assert!(save_to_path(destination.clone(), oversized.len() as u64, Download::new(), |_| {
            std::future::ready(Ok((STANDARD.encode(&oversized), 0, oversized.len() as u64)))
        }).await.is_err());
        assert_eq!(std::fs::read(&destination).unwrap(), b"original");
        assert_eq!(std::fs::read_dir(directory.path()).unwrap().count(), 1);
    }

    #[tokio::test]
    async fn later_failure_and_cancellation_do_not_replace_destination() {
        let directory = tempfile::tempdir().unwrap();
        let destination = directory.path().join("download");
        std::fs::write(&destination, b"original").unwrap();
        let failed = save_to_path(destination.clone(), 6, Download::new(), |offset| {
            std::future::ready(if offset == 0 { Ok((STANDARD.encode(b"new"), 0, 6)) } else { Err(invalid_chunk()) })
        }).await;
        assert!(failed.is_err());
        let job = Download::new();
        let cancel = Arc::clone(&job);
        assert!(!save_to_path(destination.clone(), 6, job, |offset| {
            if offset > 0 { cancel.cancel(); }
            std::future::ready(Ok((STANDARD.encode(b"new"), offset, 6)))
        }).await.unwrap());
        assert_eq!(std::fs::read(destination).unwrap(), b"original");
        assert_eq!(std::fs::read_dir(directory.path()).unwrap().count(), 1);
    }

    #[tokio::test]
    async fn cancellation_interrupts_an_in_flight_read_without_replacing_a_file() {
        let directory = tempfile::tempdir().unwrap();
        let destination = directory.path().join("download");
        std::fs::write(&destination, b"original").unwrap();
        let job = Download::new();
        let cancel = Arc::clone(&job);
        let (sender, receiver) = tokio::sync::oneshot::channel();
        let task_destination = destination.clone();
        let mut sender = Some(sender);
        let task = tokio::spawn(async move {
            save_to_path(task_destination, 3, job, move |_| {
                if let Some(sender) = sender.take() { let _ = sender.send(()); }
                std::future::pending::<Result<(String, u64, u64)>>()
            }).await
        });
        receiver.await.unwrap();
        assert!(cancel.cancel());
        assert!(!task.await.unwrap().unwrap());
        assert_eq!(std::fs::read(destination).unwrap(), b"original");
        assert_eq!(std::fs::read_dir(directory.path()).unwrap().count(), 1);
    }

    #[test]
    fn cancellation_cannot_claim_to_stop_a_completed_commit() {
        let job = Download::new();
        *job.phase.lock() = Phase::Saved;
        assert!(!job.cancel());
        assert!(!job.cancelled());
    }

    #[test]
    fn suggested_names_never_supply_directories() {
        assert_eq!(suggested_name("/private/report.html"), "report.html");
        assert_eq!(suggested_name("C:\\private\\report.zip"), "report.zip");
        for name in ["", "/", ".", "..", "bad\nname"] {
            assert_eq!(suggested_name(name), "attachment");
        }
    }
}
