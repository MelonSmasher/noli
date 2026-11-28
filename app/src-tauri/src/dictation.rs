//! Device-local speech capture and verified, pinned model storage.
//! CPAL streams and native models live on one dedicated thread, never a webview thread.
use cpal::traits::{DeviceTrait, HostTrait, StreamTrait};
use futures::StreamExt;
use parking_lot::Mutex;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::{
    collections::HashSet,
    fs,
    io::{Read, Write},
    path::{Path, PathBuf},
    sync::{Arc, Weak, mpsc},
    time::{Duration, Instant},
};
use tauri::Emitter;
use transcribe_cpp::{CancelToken, Model, RunOptions, Session};

const DEFAULT_MODEL: &str = "parakeet-tdt-0.6b-v3";
const MAX_SECONDS: usize = 120;
const RATE: usize = 16_000;
const EVENT: &str = "noli://dictation";
const TRANSCRIPT_EVENT: &str = "noli://dictation-transcript";
const INTERIM_INTERVAL: Duration = Duration::from_secs(1);
const INTERIM_SECONDS: usize = 12;
const INTERIM_OVERLAP_SECONDS: usize = 3;
type Result<T, E = String> = std::result::Result<T, E>;

#[derive(Clone, Debug, Deserialize)]
struct CatalogModel {
    id: String,
    name: String,
    languages: Vec<String>,
    repository: String,
    revision: String,
    filename: String,
    size_bytes: u64,
    sha256: String,
    license: String,
    source_url: String,
    base_model: String,
    attribution: String,
    license_url: String,
}
#[derive(Clone, Debug, Serialize)]
pub struct ModelStatus {
    pub id: String,
    pub name: String,
    pub languages: Vec<String>,
    pub download_bytes: u64,
    pub installed_bytes: u64,
    pub installed: bool,
    pub license: String,
    pub source_url: String,
    pub base_model: String,
    pub attribution: String,
    pub license_url: String,
}
#[derive(Clone, Debug, Serialize)]
pub struct DownloadStatus {
    pub model_id: String,
    pub received: u64,
    pub total: u64,
}
#[derive(Clone, Debug, Serialize)]
pub struct Status {
    pub enabled: bool,
    pub selected_model: Option<String>,
    pub active_model: Option<String>,
    pub microphone: Option<String>,
    pub models: Vec<ModelStatus>,
    pub download: Option<DownloadStatus>,
    pub error: Option<String>,
}
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(default)]
struct Settings {
    enabled: bool,
    selected_model: Option<String>,
    microphone: Option<String>,
}
impl Default for Settings {
    fn default() -> Self {
        Self {
            enabled: false,
            selected_model: Some(DEFAULT_MODEL.into()),
            microphone: None,
        }
    }
}
impl Status {
    fn configure(
        &mut self,
        enabled: Option<bool>,
        model_id: Option<String>,
        microphone: Option<String>,
    ) {
        if let Some(value) = enabled {
            self.enabled = value;
        }
        if let Some(id) = model_id {
            self.selected_model = Some(id);
        }
        if self.enabled && self.selected_model.is_none() {
            self.selected_model = Some(DEFAULT_MODEL.into());
        }
        if let Some(name) = microphone {
            self.microphone = if name.is_empty() { None } else { Some(name) };
        }
        self.error = None;
    }
    fn deleting(&mut self, id: &str) {
        if self.selected_model.as_deref() == Some(id) || self.active_model.as_deref() == Some(id) {
            self.enabled = false;
            self.selected_model = None;
        }
        if !self.enabled {
            self.active_model = None;
        }
    }
}
fn persist_settings(root: &Path, status: &Status) -> Result<()> {
    let settings = Settings {
        enabled: status.enabled,
        selected_model: status.selected_model.clone(),
        microphone: status.microphone.clone(),
    };
    let bytes = serde_json::to_vec_pretty(&settings).map_err(|e| e.to_string())?;
    let mut file = tempfile::NamedTempFile::new_in(root).map_err(|e| e.to_string())?;
    file.write_all(&bytes).map_err(|e| e.to_string())?;
    file.as_file().sync_all().map_err(|e| e.to_string())?;
    file.persist(root.join("settings.json"))
        .map_err(|e| e.to_string())?;
    Ok(())
}
/// Streams a download to its temporary file and digest on a blocking thread:
/// hashing and file writes never run on a Tokio worker.
fn download_writer<C: AsRef<[u8]>>(
    mut file: tempfile::NamedTempFile,
    mut chunks: tokio::sync::mpsc::Receiver<C>,
) -> Result<(tempfile::NamedTempFile, String)> {
    let mut digest = Sha256::new();
    while let Some(chunk) = chunks.blocking_recv() {
        digest.update(chunk.as_ref());
        file.write_all(chunk.as_ref())
            .map_err(|e| format!("Could not store dictation model: {e}"))?;
    }
    Ok((file, format!("{:x}", digest.finalize())))
}
#[derive(Debug)]
struct Recording {
    id: String,
    cancel: CancelToken,
    stopping: CancelToken,
}
fn reserve_recording(
    recording: &mut Option<Recording>,
    cancelled: &HashSet<String>,
    id: &str,
    cancel: CancelToken,
) -> Result<CancelToken> {
    if recording.is_some() {
        return Err("A dictation recording is already active".into());
    }
    if cancelled.contains(id) {
        return Err("Recording was cancelled".into());
    }
    let stopping = CancelToken::new();
    *recording = Some(Recording {
        id: id.into(),
        cancel,
        stopping: stopping.clone(),
    });
    Ok(stopping)
}
/// A cancelled download: its task, for pruning by actual completion, and
/// its completion, awaitable by any number of deletes.
#[derive(Clone)]
struct Retiring {
    task: tokio::task::AbortHandle,
    done: futures::future::Shared<std::pin::Pin<Box<dyn Future<Output = ()> + Send>>>,
}
struct DownloadJob {
    cancel: tokio::sync::watch::Sender<bool>,
    join: tauri::async_runtime::JoinHandle<()>,
}
struct Inner {
    /// `None` only in tests, which observe state instead of events.
    app: Option<tauri::AppHandle>,
    root: PathBuf,
    catalog: Vec<CatalogModel>,
    status: Mutex<Status>,
    recording: Mutex<Option<Recording>>,
    cancelled: Mutex<HashSet<String>>,
    /// Orders settings and model-file changes (configure, delete). Recording
    /// never takes it, and configure releases it before awaiting a native
    /// model load, so starting a recording never waits behind either.
    config: tokio::sync::Mutex<()>,
    download: Mutex<Option<DownloadJob>>,
    /// Cancelled downloads still finishing (they may be in their final fsync
    /// and rename). Delete waits for these before removing a model file.
    /// Shared, so a delete that is itself cancelled leaves them tracked.
    retiring: Mutex<Vec<Retiring>>,
    /// Identifies the current download. Changed under the status lock, and
    /// every download publication (progress, result, activation) checks it
    /// under that lock, so a replaced download publishes nothing.
    download_generation: std::sync::atomic::AtomicU64,
    sender: mpsc::Sender<NativeCommand>,
    stopped: std::sync::atomic::AtomicBool,
    #[cfg(feature = "qualification")]
    qualification: Mutex<Option<QualificationRecording>>,
}
#[derive(Clone)]
pub struct DictationState(Arc<Inner>);
impl std::fmt::Debug for DictationState {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("DictationState").finish_non_exhaustive()
    }
}

type Reply<T> = tokio::sync::oneshot::Sender<Result<T>>;
/// The native reply a configure awaits after releasing its gate.
enum Pending {
    None,
    Load(String, tokio::sync::oneshot::Receiver<Result<bool>>),
    Unload(tokio::sync::oneshot::Receiver<Result<()>>),
}
/// Verifies and loads a model file. Runs on a loader thread, never the native
/// worker, so recording commands are answered while a model loads.
type Loader = fn(&Path, &CatalogModel) -> Result<Model>;
enum CaptureInput {
    Microphone,
    #[cfg(feature = "qualification")]
    Fixture(FixtureInput),
}
enum NativeCommand {
    /// Records with whichever model the worker has loaded.
    Start {
        id: String,
        input: CaptureInput,
        microphone: Option<String>,
        cancel: CancelToken,
        stopping: CancelToken,
        reply: Reply<()>,
    },
    Stop {
        id: String,
        requested: Instant,
        reply: Reply<String>,
    },
    Cancel(String),
    /// Replies `true` once this model is installed, `false` if a later Load
    /// or Unload superseded it.
    Load {
        model: PathBuf,
        reply: Reply<bool>,
    },
    /// A loader thread finished; installed unless superseded.
    Loaded {
        generation: u64,
        model: PathBuf,
        result: Result<Model>,
        reply: Reply<bool>,
    },
    Unload(Reply<()>),
    Microphones(Reply<Vec<String>>),
    Shutdown,
}
fn load_model(path: &Path, entry: &CatalogModel) -> Result<Model> {
    verify_local(path, entry)?;
    Model::load(path).map_err(|e| e.to_string())
}

impl DictationState {
    pub fn new(app: Option<tauri::AppHandle>, data_dir: PathBuf) -> Result<Self> {
        let root = data_dir.join("dictation");
        fs::create_dir_all(&root).map_err(|e| e.to_string())?;
        let catalog: Vec<CatalogModel> =
            serde_json::from_str(include_str!("dictation-models.json"))
                .map_err(|e| e.to_string())?;
        let settings_path = root.join("settings.json");
        let (mut settings, settings_error) = match noli_platform::fs::read(&settings_path) {
            Ok(bytes) => match serde_json::from_slice::<Settings>(&bytes) {
                Ok(settings) => (settings, None),
                Err(e) => (
                    Settings {
                        enabled: false,
                        selected_model: None,
                        microphone: None,
                    },
                    Some(format!("Invalid dictation settings: {e}")),
                ),
            },
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => (Settings::default(), None),
            Err(e) => (
                Settings {
                    enabled: false,
                    selected_model: None,
                    microphone: None,
                },
                Some(format!("Could not read dictation settings: {e}")),
            ),
        };
        if settings
            .selected_model
            .as_ref()
            .is_some_and(|id| !catalog.iter().any(|m| &m.id == id))
        {
            settings.selected_model = None;
            settings.enabled = false;
        }
        let models = catalog
            .iter()
            .map(|m| {
                let path = root.join(format!("{}.gguf", m.id));
                let bytes = fs::symlink_metadata(&path)
                    .ok()
                    .filter(|s| s.is_file())
                    .map(|s| s.len())
                    .unwrap_or(0);
                ModelStatus {
                    id: m.id.clone(),
                    name: m.name.clone(),
                    languages: m.languages.clone(),
                    download_bytes: m.size_bytes,
                    installed_bytes: bytes,
                    installed: bytes == m.size_bytes,
                    license: m.license.clone(),
                    source_url: m.source_url.clone(),
                    base_model: m.base_model.clone(),
                    attribution: m.attribution.clone(),
                    license_url: m.license_url.clone(),
                }
            })
            .collect();
        let (sender, receiver) = mpsc::channel();
        let status = Status {
            enabled: settings.enabled,
            selected_model: settings.selected_model,
            active_model: None,
            microphone: settings.microphone,
            models,
            download: None,
            error: settings_error,
        };
        let state = Self::build(app, root, catalog, status, sender);
        // The worker keeps only a weak reference, so shutdown cannot retain app state.
        let inner = Arc::downgrade(&state.0);
        std::thread::Builder::new()
            .name("noli-dictation".into())
            .spawn(move || native_worker(receiver, inner, load_model))
            .map_err(|e| e.to_string())?;
        Ok(state)
    }
    /// Applies saved settings that enable dictation: loads, or downloads, the
    /// selected model. Separate from [`Self::new`] so a startup that fails
    /// after constructing dictation never begins this work.
    pub fn apply_saved(&self) {
        if self.status().enabled {
            let copy = self.clone();
            tauri::async_runtime::spawn(async move {
                if let Err(e) = copy.configure(None, None, None).await {
                    copy.fail(e);
                }
            });
        }
    }
    fn build(
        app: Option<tauri::AppHandle>,
        root: PathBuf,
        catalog: Vec<CatalogModel>,
        status: Status,
        sender: mpsc::Sender<NativeCommand>,
    ) -> Self {
        Self(Arc::new(Inner {
            app,
            root,
            catalog,
            status: Mutex::new(status),
            recording: Mutex::new(None),
            cancelled: Mutex::new(HashSet::new()),
            config: tokio::sync::Mutex::new(()),
            download: Mutex::new(None),
            retiring: Mutex::new(Vec::new()),
            download_generation: std::sync::atomic::AtomicU64::new(0),
            sender,
            stopped: std::sync::atomic::AtomicBool::new(false),
            #[cfg(feature = "qualification")]
            qualification: Mutex::new(None),
        }))
    }
    pub fn shutdown(&self) {
        self.0
            .stopped
            .store(true, std::sync::atomic::Ordering::SeqCst);
        if let Some(job) = self.0.download.lock().as_ref() {
            let _ = job.cancel.send(true);
        }
        self.cancel_current();
        let _ = self.0.sender.send(NativeCommand::Shutdown);
    }
    pub fn status(&self) -> Status {
        self.0.status.lock().clone()
    }
    fn emit(&self) {
        if let Some(app) = &self.0.app {
            let _ = app.emit(EVENT, self.status());
        }
    }
    fn fail(&self, error: String) {
        self.0.status.lock().error = Some(error);
        self.emit();
    }
    fn path(&self, id: &str) -> PathBuf {
        self.0.root.join(format!("{id}.gguf"))
    }
    fn model(&self, id: &str) -> Result<CatalogModel> {
        self.0
            .catalog
            .iter()
            .find(|m| m.id == id)
            .cloned()
            .ok_or_else(|| "Unknown dictation model".into())
    }
    /// Persists settings (fsync and rename) on the blocking pool.
    async fn save(&self) -> Result<()> {
        let (root, status) = (self.0.root.clone(), self.status());
        tauri::async_runtime::spawn_blocking(move || persist_settings(&root, &status))
            .await
            .map_err(|e| e.to_string())?
    }
    fn cancel_current(&self) {
        if let Some(recording) = self.0.recording.lock().take() {
            recording.cancel.cancel();
            let _ = self.0.sender.send(NativeCommand::Cancel(recording.id));
        }
    }
    /// Cancels the current download without waiting for it. Its task is kept
    /// in `retiring` until it ends (it may be in its final fsync and rename),
    /// and the generation change (under the status lock) stops it publishing.
    fn cancel_download(&self) {
        let job = self.0.download.lock().take();
        {
            let mut status = self.0.status.lock();
            self.0.download_generation.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            status.download = None;
        }
        let mut retiring = self.0.retiring.lock();
        // Reclaimed as soon as each task has actually finished, whether or not
        // anything awaited it.
        retiring.retain(|download| !download.task.is_finished());
        if let Some(job) = job {
            let _ = job.cancel.send(true);
            let task = job.join.inner().abort_handle();
            let done = futures::FutureExt::shared(Box::pin(async move { let _ = job.join.await; })
                as std::pin::Pin<Box<dyn Future<Output = ()> + Send>>);
            retiring.push(Retiring { task, done });
        }
    }
    /// Waits until no cancelled download can still write a model file. Waits
    /// on shared handles and removes only finished tasks, so a caller that is
    /// cancelled meanwhile never drops another waiter's ownership.
    async fn await_retired_downloads(&self) {
        let retiring = self.0.retiring.lock().clone();
        for download in retiring {
            download.done.await;
        }
        self.0.retiring.lock().retain(|download| !download.task.is_finished());
    }
    pub async fn configure(
        &self,
        enabled: Option<bool>,
        model_id: Option<String>,
        microphone: Option<String>,
    ) -> Result<Status> {
        // The native command is queued under the gate, so consecutive changes
        // reach the worker in order; its reply is awaited after release.
        let pending = {
            let _config = self.0.config.lock().await;
            if self.0.stopped.load(std::sync::atomic::Ordering::SeqCst) {
                return Err("Dictation is shutting down".into());
            }
            if let Some(id) = model_id.as_ref() {
                self.model(id)?;
            }
            // A replaced download stops at its next chunk and publishes nothing.
            self.cancel_download();
            self.cancel_current();
            let previous = self.status();
            self.0
                .status
                .lock()
                .configure(enabled, model_id.clone(), microphone);
            // Settings persistence stays under the gate so the file always
            // matches the latest status (on the blocking pool; recording
            // never waits on this gate).
            if let Err(e) = self.save().await {
                *self.0.status.lock() = previous;
                self.emit();
                return Err(e);
            }
            let status = self.status();
            if status.enabled
                && let Some(id) = status.selected_model.as_ref()
            {
                let model = self.model(id)?;
                if !status.models.iter().any(|m| &m.id == id && m.installed) {
                    self.begin_download(model);
                    Pending::None
                } else {
                    match self.send_load(id) {
                        Ok(loaded) => Pending::Load(id.clone(), loaded),
                        Err(error) => { self.fail(error); Pending::None }
                    }
                }
            } else {
                self.0.status.lock().active_model = None;
                let (reply, result) = tokio::sync::oneshot::channel();
                self.0
                    .sender
                    .send(NativeCommand::Unload(reply))
                    .map_err(|e| e.to_string())?;
                Pending::Unload(result)
            }
        };
        match pending {
            Pending::Load(id, loaded) => {
                if let Err(error) = self.finish_load(&id, loaded).await {
                    self.fail(error);
                }
            }
            Pending::Unload(unloaded) => unloaded.await.map_err(|e| e.to_string())??,
            Pending::None => {}
        }
        self.emit();
        Ok(self.status())
    }
    fn send_load(&self, id: &str) -> Result<tokio::sync::oneshot::Receiver<Result<bool>>> {
        let (reply, result) = tokio::sync::oneshot::channel();
        self.0
            .sender
            .send(NativeCommand::Load {
                model: self.path(id),
                reply,
            })
            .map_err(|e| e.to_string())?;
        Ok(result)
    }
    /// The model becomes active only if the worker installed it (no later
    /// load or unload superseded it) and it is still the enabled selection.
    async fn finish_load(&self, id: &str, loaded: tokio::sync::oneshot::Receiver<Result<bool>>) -> Result<()> {
        let installed = loaded.await.map_err(|e| e.to_string())??;
        let mut status = self.0.status.lock();
        if installed && status.enabled && status.selected_model.as_deref() == Some(id) {
            status.active_model = Some(id.into());
        }
        Ok(())
    }
    async fn activate(&self, id: &str) -> Result<()> {
        let loaded = self.send_load(id)?;
        self.finish_load(id, loaded).await
    }
    fn begin_download(&self, model: CatalogModel) {
        self.spawn_download(model, |state, model, cancelled, generation| async move {
            state.download_model(&model, cancelled, generation).await
        });
    }
    /// Runs `fetch` (which stores the verified model file) as the current
    /// download and publishes its outcome.
    fn spawn_download<F, Fut>(&self, model: CatalogModel, fetch: F)
    where
        F: FnOnce(DictationState, CatalogModel, tokio::sync::watch::Receiver<bool>, u64) -> Fut + Send + 'static,
        Fut: Future<Output = Result<bool>> + Send + 'static,
    {
        let (cancel, receiver) = tokio::sync::watch::channel(false);
        // `shutdown` sets `stopped` before it takes this lock to cancel the
        // registered job, so a download either sees `stopped` here or is
        // cancelled by it, even when a configure resumed after shutdown.
        let mut job = self.0.download.lock();
        if self.0.stopped.load(std::sync::atomic::Ordering::SeqCst) {
            return;
        }
        let generation = {
            let mut status = self.0.status.lock();
            status.download = Some(DownloadStatus {
                model_id: model.id.clone(),
                received: 0,
                total: model.size_bytes,
            });
            self.0.download_generation.load(std::sync::atomic::Ordering::SeqCst)
        };
        let state = self.clone();
        let join = tauri::async_runtime::spawn(async move {
            let outcome = fetch(state.clone(), model.clone(), receiver, generation).await;
            // A cancelled download may still finish storing the verified file:
            // it is installed, but only the current download publishes its
            // progress, errors and activation. The generation is compared, and
            // the activation queued, under the status lock that cancellation
            // changes it under, so a newer configure's load always follows.
            let loading = {
                let mut status = state.0.status.lock();
                let current = state.0.download_generation.load(std::sync::atomic::Ordering::SeqCst) == generation;
                if current { status.download = None; }
                match outcome.as_ref() {
                    Ok(true) => {
                        if let Some(entry) = status.models.iter_mut().find(|m| m.id == model.id) {
                            entry.installed = true;
                            entry.installed_bytes = model.size_bytes;
                        }
                    }
                    Ok(false) => {}
                    Err(e) if current => status.error = Some(e.clone()),
                    Err(_) => {}
                }
                (current
                    && matches!(outcome, Ok(true))
                    && !state.0.stopped.load(std::sync::atomic::Ordering::SeqCst)
                    && status.enabled
                    && status.selected_model.as_deref() == Some(model.id.as_str()))
                    .then(|| state.send_load(&model.id))
            };
            if let Some(loading) = loading {
                let result = match loading {
                    Ok(loaded) => state.finish_load(&model.id, loaded).await,
                    Err(error) => Err(error),
                };
                if let Err(error) = result {
                    state.fail(error);
                }
            }
            state.emit();
        });
        *job = Some(DownloadJob { cancel, join });
    }
    async fn download_model(
        &self,
        model: &CatalogModel,
        mut cancelled: tokio::sync::watch::Receiver<bool>,
        generation: u64,
    ) -> Result<bool> {
        if *cancelled.borrow() || self.0.stopped.load(std::sync::atomic::Ordering::SeqCst) {
            return Ok(false);
        }
        let client = reqwest::Client::builder()
            .connect_timeout(Duration::from_secs(30))
            .timeout(Duration::from_secs(3600))
            .build()
            .map_err(|e| e.to_string())?;
        let url = format!(
            "https://huggingface.co/{}/resolve/{}/{}",
            model.repository, model.revision, model.filename
        );
        let response = tokio::select! { _ = cancelled.changed() => return Ok(false), result = client.get(url).send() => result.map_err(|e| e.to_string())?.error_for_status().map_err(|e| e.to_string())? };
        if response
            .content_length()
            .is_some_and(|length| length != model.size_bytes)
        {
            return Err("Model download size differs from the pinned catalog".into());
        }
        // Hashing and file writes run on a blocking writer fed in order. The
        // tempfile owns and removes every partial download, including
        // cancellation and HTTP errors (dropping the sender ends the writer).
        let root = self.0.root.clone();
        let (chunks, receiver) = tokio::sync::mpsc::channel(8);
        let writer = tauri::async_runtime::spawn_blocking(move || {
            let file = tempfile::NamedTempFile::new_in(&root).map_err(|e| e.to_string())?;
            download_writer(file, receiver)
        });
        let mut stream = response.bytes_stream();
        let mut received = 0_u64;
        let mut emitted = Instant::now();
        loop {
            if *cancelled.borrow() {
                return Ok(false);
            }
            let next = tokio::select! { _ = cancelled.changed() => return Ok(false), next = stream.next() => next };
            let Some(chunk) = next else { break };
            let chunk = chunk.map_err(|e| e.to_string())?;
            received += chunk.len() as u64;
            if received > model.size_bytes {
                return Err("Model download exceeded pinned artifact size".into());
            }
            if chunks.send(chunk).await.is_err() {
                // The writer stopped early; its error explains why.
                break;
            }
            if emitted.elapsed() >= Duration::from_millis(100) {
                if let Some(progress) = self.0.status.lock().download.as_mut()
                    .filter(|_| self.0.download_generation.load(std::sync::atomic::Ordering::SeqCst) == generation)
                {
                    progress.received = received;
                }
                self.emit();
                emitted = Instant::now();
            }
        }
        drop(chunks);
        let (file, digest) = writer.await.map_err(|e| e.to_string())??;
        verify_artifact(received, &digest, model)?;
        if *cancelled.borrow() || self.0.stopped.load(std::sync::atomic::Ordering::SeqCst) {
            return Ok(false);
        }
        // Flushing a multi-hundred-megabyte model can take seconds; keep it
        // off the async workers that also run connection and stream tasks.
        let destination = self.path(&model.id);
        tauri::async_runtime::spawn_blocking(move || {
            file.as_file().sync_all().map_err(|e| e.to_string())?;
            file.persist(destination).map_err(|e| e.to_string())?;
            Ok(true)
        })
        .await
        .map_err(|e| e.to_string())?
    }
    /// Holds the config gate throughout: the model file must not be recreated
    /// by its download or reloaded by a configure while it is removed.
    /// Recording never takes this gate.
    pub async fn delete(&self, id: String) -> Result<Status> {
        let _config = self.0.config.lock().await;
        self.model(&id)?;
        let targets_download = self
            .status()
            .download
            .as_ref()
            .is_some_and(|download| download.model_id == id);
        if targets_download {
            self.cancel_download();
        }
        // A cancelled download may be in its final rename: wait for every one,
        // so none can recreate the file after it is removed.
        self.await_retired_downloads().await;
        let before = self.status();
        if before.active_model.as_deref() == Some(&id)
            || before.selected_model.as_deref() == Some(&id)
        {
            self.cancel_current();
            // FIFO reply guarantees no inference or loaded model still owns this file.
            let (reply, result) = tokio::sync::oneshot::channel();
            self.0
                .sender
                .send(NativeCommand::Unload(reply))
                .map_err(|e| e.to_string())?;
            result.await.map_err(|e| e.to_string())??;
        }
        let previous = self.status();
        self.0.status.lock().deleting(&id);
        if let Err(e) = self.save().await {
            *self.0.status.lock() = previous;
            return Err(e);
        }
        // The path is derived exclusively from the compiled catalog, never user paths.
        let path = self.path(&id);
        let removed = tauri::async_runtime::spawn_blocking(move || match fs::remove_file(path) {
            Ok(()) => Ok(()),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
            Err(e) => Err(e.to_string()),
        }).await.map_err(|e| e.to_string())?;
        if let Err(e) = removed {
            self.fail(e.clone());
            return Err(e);
        }
        {
            let mut status = self.0.status.lock();
            if let Some(model) = status.models.iter_mut().find(|m| m.id == id) {
                model.installed = false;
                model.installed_bytes = 0;
            }
            status.error = None;
        }
        let remaining = self.status();
        if remaining.enabled
            && remaining.active_model.is_none()
            && let Some(selected) = remaining.selected_model.as_ref()
            && remaining.models.iter().any(|m| &m.id == selected && m.installed)
            && let Err(error) = self.activate(selected).await
        {
            self.fail(error);
        }
        self.emit();
        Ok(self.status())
    }
    pub async fn start(&self, id: String) -> Result<()> {
        self.start_input(id, CaptureInput::Microphone).await
    }
    async fn start_input(&self, id: String, input: CaptureInput) -> Result<()> {
        uuid::Uuid::parse_str(&id).map_err(|_| "Invalid recording identifier".to_string())?;
        // No config gate: a settings change or model load never delays recording.
        if self.0.stopped.load(std::sync::atomic::Ordering::SeqCst) {
            return Err("Dictation is shutting down".into());
        }
        if self.0.cancelled.lock().contains(&id) {
            return Err("Recording was cancelled".into());
        }
        let status = self.status();
        if !status.enabled {
            return Err("Enable dictation first".into());
        }
        // The worker records with the model it has loaded: a model change in
        // progress never delays or fails a recording.
        status.active_model.ok_or("Dictation model is not ready")?;
        if !status.models.iter().any(|m| m.installed) {
            return Err("Dictation model has not finished downloading".into());
        }
        let cancel = CancelToken::new();
        let stopping = {
            let mut recording = self.0.recording.lock();
            // Cancellation shares this lock with reservation and aborts the same token.
            reserve_recording(
                &mut recording,
                &self.0.cancelled.lock(),
                &id,
                cancel.clone(),
            )?
        };
        #[cfg(feature = "qualification")]
        if let CaptureInput::Fixture(fixture) = &input {
            *self.0.qualification.lock() = Some(QualificationRecording {
                recording_id: id.clone(), phase: "starting", progress: fixture.progress.clone(),
                transcript: None, revisions: 0, text: None, error: None,
            });
        }
        let (reply, result) = tokio::sync::oneshot::channel();
        let send = self.0.sender.send(NativeCommand::Start {
            id: id.clone(),
            input,
            microphone: status.microphone,
            cancel,
            stopping,
            reply,
        });
        let outcome = match send {
            Ok(()) => result.await.map_err(|e| e.to_string())?,
            Err(e) => Err(e.to_string()),
        };
        #[cfg(feature = "qualification")]
        if let Some(recording) = self.0.qualification.lock().as_mut().filter(|r| r.recording_id == id)
            && recording.phase != "cancelled"
        {
            recording.phase = if outcome.is_ok() { "recording" } else { "failed" };
            recording.error = outcome.as_ref().err().cloned();
        }
        if outcome.is_err() {
            self.finish_recording(&id);
        } else {
            self.emit();
        }
        outcome
    }
    fn finish_recording(&self, id: &str) {
        let mut recording = self.0.recording.lock();
        if recording.as_ref().is_some_and(|r| r.id == id) {
            recording.take();
        }
        drop(recording);
        self.emit();
    }
    pub fn cancel(&self, id: &str) -> Result<()> {
        uuid::Uuid::parse_str(id).map_err(|_| "Invalid recording identifier".to_string())?;
        let mut recording = self.0.recording.lock();
        let mut cancelled = self.0.cancelled.lock();
        if cancelled.len() >= 4096 && !cancelled.contains(id) {
            // Recording IDs are UUIDv7: lexical order evicts the oldest completed
            // race tombstone instead of imposing an application-lifetime limit.
            if let Some(oldest) = cancelled.iter().min().cloned() {
                cancelled.remove(&oldest);
            }
        }
        cancelled.insert(id.to_owned());
        if recording.as_ref().is_some_and(|r| r.id == id)
            && let Some(r) = recording.take()
        {
            r.cancel.cancel();
            #[cfg(feature = "qualification")]
            r.stopping.cancel();
        }
        let _ = self.0.sender.send(NativeCommand::Cancel(id.into()));
        drop(cancelled);
        drop(recording);
        #[cfg(feature = "qualification")]
        if let Some(recording) = self.0.qualification.lock().as_mut().filter(|r| r.recording_id == id) {
            recording.phase = "cancelled";
            recording.text = None;
        }
        self.emit();
        Ok(())
    }
    pub async fn stop(&self, id: String) -> Result<String> {
        {
            let mut recording = self.0.recording.lock();
            let active = recording
                .as_mut()
                .filter(|recording| recording.id == id)
                .ok_or("Recording is no longer active")?;
            active.stopping.cancel();
        }
        #[cfg(feature = "qualification")]
        if let Some(recording) = self.0.qualification.lock().as_mut().filter(|r| r.recording_id == id)
            && recording.phase != "cancelled"
        {
            recording.phase = "transcribing";
        }
        let (reply, result) = tokio::sync::oneshot::channel();
        self.0
            .sender
            .send(NativeCommand::Stop {
                id: id.clone(),
                requested: Instant::now(),
                reply,
            })
            .map_err(|e| e.to_string())?;
        let outcome = result.await.map_err(|e| e.to_string())?;
        #[cfg(feature = "qualification")]
        if let Some(recording) = self.0.qualification.lock().as_mut().filter(|r| r.recording_id == id)
            && recording.phase != "cancelled"
        {
            recording.phase = if outcome.is_ok() { "completed" } else { "failed" };
            recording.text = outcome.as_ref().ok().cloned();
            recording.error = outcome.as_ref().err().cloned();
        }
        self.finish_recording(&id);
        if let Err(error) = outcome.as_ref() {
            self.fail(error.clone());
        }
        outcome
    }
}

/// One bounded observation of the real worker, never an alternate recognizer.
#[cfg(feature = "qualification")]
struct QualificationRecording {
    recording_id: String,
    phase: &'static str,
    progress: Arc<FixtureProgress>,
    transcript: Option<TranscriptUpdate>,
    revisions: u64,
    text: Option<String>,
    error: Option<String>,
}

#[cfg(feature = "qualification")]
impl DictationState {
    /// Private qualification-controller operations. The caller must first enforce
    /// its owner-only marked sandbox and use this sandbox's managed state.
    /// `prepare` enables a pinned catalog model, defaulting to Moonshine Tiny.
    /// It uses the production downloader/verifier/loader; poll `status` until
    /// `status.active_model` matches, or `status.error` reports the real failure.
    /// `start` requires a UUID and local audio path. It decodes off-thread, then
    /// feeds the actual worker in 20 ms frames without opening/enumerating CPAL.
    /// EOF leaves the recording active for an explicit `stop` or `cancel`.
    /// `stop` awaits real final inference; `cancel` reaches its native token
    /// immediately, including while another control call is awaiting `stop`.
    /// Call from the dedicated controller thread with async_runtime::block_on,
    /// never the native UI thread. This is not a production invoke command.
    pub(crate) async fn qualification_operation(
        &self,
        operation: &str,
        recording_id: Option<String>,
        audio_path: Option<PathBuf>,
        model_id: Option<String>,
    ) -> Result<serde_json::Value> {
        match operation {
            "prepare" => {
                self.configure(Some(true), Some(model_id.unwrap_or_else(|| "moonshine-tiny".into())), None).await?;
            }
            "start" => {
                let id = recording_id.ok_or("start requires recording_id")?;
                uuid::Uuid::parse_str(&id).map_err(|_| "Invalid recording identifier".to_string())?;
                let path = audio_path.ok_or("start requires audio_path")?;
                let fixture = tauri::async_runtime::spawn_blocking(move || FixtureInput::decode(&path))
                    .await.map_err(|e| e.to_string())??;
                self.start_input(id, CaptureInput::Fixture(fixture)).await?;
            }
            "stop" => {
                let id = recording_id.ok_or("stop requires recording_id")?;
                self.stop(id).await?;
            }
            "cancel" => {
                let id = recording_id.ok_or("cancel requires recording_id")?;
                self.cancel(&id)?;
            }
            "status" => {}
            _ => return Err(format!("Unknown dictation qualification operation: {operation}")),
        }
        let active_recording = self.0.recording.lock().as_ref().map(|recording| serde_json::json!({
            "recording_id": recording.id,
            "stopping": recording.stopping.is_cancelled(),
            "cancelled": recording.cancel.is_cancelled(),
        }));
        let recording = self.0.qualification.lock().as_ref().map(|recording| serde_json::json!({
            "recording_id": recording.recording_id,
            "phase": recording.phase,
            "samples": recording.progress.samples.load(std::sync::atomic::Ordering::Acquire),
            "total_samples": recording.progress.total_samples,
            "fixture_bytes": recording.progress.bytes,
            "sample_rate": recording.progress.rate,
            "input_finished": recording.progress.finished.load(std::sync::atomic::Ordering::Acquire),
            "transcript_revisions": recording.revisions,
            "transcript": recording.transcript,
            "text": recording.text,
            "error": recording.error,
        }));
        Ok(serde_json::json!({
            "supported": true,
            "platform": std::env::consts::OS,
            "arch": std::env::consts::ARCH,
            "backend": "transcribe-cpp",
            "input": "fixture-only",
            "recordingId": recording.as_ref().and_then(|r| r.get("recording_id")),
            "fixtureBytes": recording.as_ref().and_then(|r| r.get("fixture_bytes")),
            "fixtureSamples": recording.as_ref().and_then(|r| r.get("total_samples")),
            "currentModel": self.status().active_model,
            "status": self.status(),
            "active_recording": active_recording,
            "recording": recording,
        }))
    }
}

fn verify_artifact(bytes: u64, digest: &str, model: &CatalogModel) -> Result<()> {
    if bytes != model.size_bytes {
        return Err("Incomplete dictation model download".into());
    }
    if digest != model.sha256 {
        return Err("Dictation model SHA-256 verification failed".into());
    }
    Ok(())
}
fn verify_local(path: &Path, model: &CatalogModel) -> Result<()> {
    let metadata = fs::symlink_metadata(path).map_err(|e| e.to_string())?;
    if !metadata.is_file() {
        return Err("Dictation model must be a regular file".into());
    }
    let mut file = noli_platform::fs::open(path).map_err(|e| e.to_string())?;
    let mut digest = Sha256::new();
    let mut bytes = 0;
    let mut buffer = [0_u8; 64 * 1024];
    loop {
        let count = file.read(&mut buffer).map_err(|e| e.to_string())?;
        if count == 0 {
            break;
        }
        bytes += count as u64;
        digest.update(&buffer[..count]);
    }
    verify_artifact(bytes, &format!("{:x}", digest.finalize()), model)
}

#[derive(Debug)]
struct CaptureBuffer {
    samples: Vec<f32>,
    rate: u32,
    channels: usize,
    overflow: bool,
    error: Option<String>,
    stopping: CancelToken,
}
impl CaptureBuffer {
    fn append<T: cpal::Sample>(&mut self, data: &[T])
    where
        f32: cpal::FromSample<T>,
    {
        if self.stopping.is_cancelled() {
            return;
        }
        let max = self.rate as usize * MAX_SECONDS;
        for frame in data.chunks_exact(self.channels) {
            if self.samples.len() >= max {
                self.overflow = true;
                break;
            }
            let mono =
                frame.iter().map(|s| s.to_sample::<f32>()).sum::<f32>() / self.channels as f32;
            self.samples.push(if mono.is_finite() {
                mono.clamp(-1.0, 1.0)
            } else {
                0.0
            });
        }
    }
}
#[derive(Clone, Debug, Serialize)]
pub struct TranscriptUpdate {
    pub recording_id: String,
    pub text: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

// Every catalog model supports offline inference, but several support neither
// streaming nor timestamps. Infer only a short current window, committing at a
// pause when possible and retaining three seconds of context at forced seams.
struct InterimTranscript {
    rate: u32,
    start: usize,
    processed: usize,
    next_due: Instant,
    committed: String,
    overlapping: bool,
    displayed: String,
    source: Vec<f32>,
    pcm: Vec<f32>,
    session: Option<Session>,
    disabled: bool,
}
impl InterimTranscript {
    fn new(rate: u32, now: Instant) -> Self {
        Self {
            rate,
            start: 0,
            processed: 0,
            next_due: now + INTERIM_INTERVAL,
            committed: String::new(),
            overlapping: false,
            displayed: String::new(),
            source: Vec::with_capacity(rate as usize * INTERIM_SECONDS),
            pcm: Vec::with_capacity(RATE * INTERIM_SECONDS),
            session: None,
            disabled: false,
        }
    }
    fn due(&self, now: Instant) -> bool {
        !self.disabled && now >= self.next_due
    }
    fn snapshot(&mut self, buffer: &Mutex<CaptureBuffer>) -> bool {
        self.source.clear();
        // Both allocations are reserved before capture starts. This lock only
        // copies <=12 seconds of PCM; VAD, resampling, and inference run outside it.
        let buffer = buffer.lock();
        if buffer.error.is_some() || buffer.overflow {
            return false;
        }
        let end = buffer
            .samples
            .len()
            .min(self.start + self.rate as usize * INTERIM_SECONDS);
        if end <= self.processed {
            return false;
        }
        self.source.extend_from_slice(&buffer.samples[self.start..end]);
        true
    }
    fn apply_hypothesis(&mut self, text: &str, end: usize, full_window: bool, pause: bool) -> Option<String> {
        let cumulative = if self.overlapping {
            join_overlap(&self.committed, text)
        } else {
            join_text(&self.committed, text)
        };
        self.processed = self.start + end;
        if full_window {
            self.committed.clone_from(&cumulative);
            self.start = self.processed;
            self.overlapping = !pause;
            if self.overlapping {
                self.start -= self.rate as usize * INTERIM_OVERLAP_SECONDS;
            }
        }
        if cumulative == self.displayed {
            return None;
        }
        self.displayed.clone_from(&cumulative);
        Some(cumulative)
    }
    fn transcribe(&mut self, model: &Model, cancel: &CancelToken) -> Result<Option<String>> {
        let full_window = self.source.len() == self.rate as usize * INTERIM_SECONDS;
        let pause = full_window
            .then(|| pause_boundary(&self.source, self.rate))
            .flatten();
        let end = pause.unwrap_or(self.source.len());
        resample_into(&self.source[..end], self.rate, &mut self.pcm);
        let text = if has_speech(&self.pcm) {
            if self.session.is_none() {
                // transcribe_run clears prior result/abort/truncation flags on
                // every call; reusing this session retains only native allocations.
                self.session = Some(model.session().map_err(|e| e.to_string())?);
            }
            infer_session(self.session.as_mut().ok_or("No inference session")?, &self.pcm, cancel)?
        } else {
            String::new()
        };
        Ok(self.apply_hypothesis(&text, end, full_window, pause.is_some()))
    }
    fn poll(
        &mut self,
        buffer: &Mutex<CaptureBuffer>,
        model: &Model,
        cancel: &CancelToken,
    ) -> Result<Option<String>> {
        if !self.due(Instant::now()) || cancel.is_cancelled() {
            return Ok(None);
        }
        let result = if self.snapshot(buffer) {
            self.transcribe(model, cancel)
        } else {
            Ok(None)
        };
        // No queued inference jobs: latency adds to the one-second quiet period.
        self.next_due = Instant::now() + INTERIM_INTERVAL;
        if result.is_err() {
            // Stop still performs the original authoritative whole-recording run
            // and surfaces its real error, never a partial successful fallback.
            self.disabled = true;
        }
        result
    }
}

fn pause_boundary(samples: &[f32], rate: u32) -> Option<usize> {
    let frame = (rate as usize / 50).max(1);
    let mut quiet = 0;
    let mut boundary = None;
    let first = rate as usize * (INTERIM_SECONDS - INTERIM_OVERLAP_SECONDS);
    for (index, samples) in samples[first..].chunks(frame).enumerate() {
        if samples.iter().map(|s| s * s).sum::<f32>() / samples.len() as f32 <= 0.000_004 {
            quiet += 1;
            if quiet >= 10 {
                boundary = Some(first + index * frame + samples.len());
            }
        } else {
            quiet = 0;
        }
    }
    boundary
}

fn join_text(prefix: &str, suffix: &str) -> String {
    match (prefix.trim(), suffix.trim()) {
        ("", suffix) => suffix.to_owned(),
        (prefix, "") => prefix.to_owned(),
        (prefix, suffix) => format!("{prefix} {suffix}"),
    }
}
fn normalized_word(word: &str) -> impl Iterator<Item = char> + '_ {
    word.chars()
        .filter(|character| character.is_alphanumeric())
        .flat_map(char::to_lowercase)
}
fn join_overlap(prefix: &str, suffix: &str) -> String {
    // Matching is only used at an actual overlapping audio seam, never for
    // repeated words inside a hypothesis. Ignore casing/punctuation revisions.
    let previous: Vec<_> = prefix.split_whitespace().rev().take(48).collect();
    let next: Vec<_> = suffix.split_whitespace().take(48).collect();
    for length in (1..=previous.len().min(next.len())).rev() {
        if previous[..length].iter().rev().zip(&next[..length]).all(|(left, right)| {
            normalized_word(left).eq(normalized_word(right))
        }) {
            let offset = suffix
                .split_whitespace()
                .nth(length)
                .map_or(suffix.len(), |word| word.as_ptr() as usize - suffix.as_ptr() as usize);
            return join_text(prefix, &suffix[offset..]);
        }
    }
    // Scripts without whitespace and words split at a window edge need a
    // character seam. Keep raw byte offsets so Unicode text is never sliced mid-codepoint.
    let previous: Vec<_> = prefix.chars().rev().filter(|c| c.is_alphanumeric()).take(256).collect();
    let next: Vec<_> = suffix.char_indices().filter(|(_, c)| c.is_alphanumeric()).take(256).collect();
    for length in (6..=previous.len().min(next.len())).rev() {
        if previous[..length].iter().rev().zip(&next[..length]).all(|(left, (_, right))| {
            left.to_lowercase().eq(right.to_lowercase())
        }) {
            let offset = next.get(length).map_or(suffix.len(), |(offset, _)| *offset);
            return join_text(prefix, &suffix[offset..]);
        }
    }
    join_text(prefix, suffix)
}

fn transcript_is_active(recording: &Option<Recording>, id: &str) -> bool {
    recording.as_ref().is_some_and(|recording| {
        recording.id == id && !recording.stopping.is_cancelled() && !recording.cancel.is_cancelled()
    })
}
fn emit_transcript(inner: &Weak<Inner>, id: &str, text: String, error: Option<String>) {
    let Some(inner) = inner.upgrade() else { return };
    // Cancellation and stop acquire the same reservation lock. Once either
    // command returns, this worker cannot enqueue another revision for its ID.
    let recording = inner.recording.lock();
    #[cfg(feature = "qualification")]
    if transcript_is_active(&recording, id)
        && let Some(observation) = inner.qualification.lock().as_mut().filter(|r| r.recording_id == id)
    {
        observation.revisions += 1;
        observation.transcript = Some(TranscriptUpdate {
            recording_id: id.to_owned(), text: text.clone(), error: error.clone(),
        });
    }
    if transcript_is_active(&recording, id)
        && let Some(app) = &inner.app
    {
        let _ = app.emit(
            TRANSCRIPT_EVENT,
            TranscriptUpdate {
                recording_id: id.to_owned(),
                text,
                error,
            },
        );
    }
}

struct Capture {
    id: String,
    stream: Option<cpal::Stream>,
    buffer: Arc<Mutex<CaptureBuffer>>,
    cancel: CancelToken,
    began: Instant,
    interim: InterimTranscript,
    #[cfg(feature = "qualification")]
    fixture: Option<FixtureReplay>,
}
impl Capture {
    fn input_active(&self) -> bool {
        #[cfg(feature = "qualification")]
        if self.fixture.is_some() {
            return true;
        }
        self.stream.is_some()
    }
    fn stop_input(&mut self) {
        self.stream.take();
        #[cfg(feature = "qualification")]
        self.fixture.take();
    }
}

#[cfg(feature = "qualification")]
struct FixtureProgress {
    samples: std::sync::atomic::AtomicUsize,
    finished: std::sync::atomic::AtomicBool,
    total_samples: usize,
    bytes: u64,
    rate: u32,
}
#[cfg(feature = "qualification")]
struct FixtureInput {
    samples: Vec<f32>,
    progress: Arc<FixtureProgress>,
}
#[cfg(feature = "qualification")]
impl FixtureInput {
    fn decode(path: &Path) -> Result<Self> {
        let bytes = fs::metadata(path).map_err(|e| e.to_string())?.len();
        let (samples, rate) = decode_file(path)?;
        if samples.is_empty() {
            return Err("Audio contains no samples".into());
        }
        let progress = Arc::new(FixtureProgress {
            samples: std::sync::atomic::AtomicUsize::new(0),
            finished: std::sync::atomic::AtomicBool::new(false),
            total_samples: samples.len(), rate, bytes,
        });
        Ok(Self { samples, progress })
    }
}

/// Dropping the sender wakes the feeder immediately, including at Stop/Cancel.
#[cfg(feature = "qualification")]
struct FixtureReplay {
    _stop: mpsc::Sender<()>,
}

#[cfg(feature = "qualification")]
fn capture_fixture(
    id: String,
    fixture: FixtureInput,
    cancel: CancelToken,
    stopping: CancelToken,
) -> Result<Capture> {
    if cancel.is_cancelled() {
        return Err("Recording was cancelled".into());
    }
    let rate = fixture.progress.rate;
    let buffer = Arc::new(Mutex::new(CaptureBuffer {
        samples: Vec::with_capacity(fixture.samples.len()), rate, channels: 1,
        overflow: false, error: None, stopping: stopping.clone(),
    }));
    let began = Instant::now();
    let (stop, stopped) = mpsc::channel::<()>();
    let output = buffer.clone();
    let cancelled = cancel.clone();
    std::thread::Builder::new()
        .name("noli-dictation-fixture".into())
        .spawn(move || {
            let frame = (rate as usize / 50).max(1);
            for (index, samples) in fixture.samples.chunks(frame).enumerate() {
                let elapsed_samples = ((index + 1) * frame).min(fixture.samples.len());
                let due = began + Duration::from_secs_f64(elapsed_samples as f64 / rate as f64);
                if stopped.recv_timeout(due.saturating_duration_since(Instant::now()))
                    != Err(mpsc::RecvTimeoutError::Timeout)
                    || cancelled.is_cancelled() || stopping.is_cancelled()
                {
                    return;
                }
                let mut output = output.lock();
                output.append(samples);
                fixture.progress.samples.store(output.samples.len(), std::sync::atomic::Ordering::Release);
            }
            fixture.progress.finished.store(true, std::sync::atomic::Ordering::Release);
        })
        .map_err(|e| format!("Could not start fixture input: {e}"))?;
    Ok(Capture {
        id, stream: None, buffer, cancel, began,
        interim: InterimTranscript::new(rate, began),
        fixture: Some(FixtureReplay { _stop: stop }),
    })
}
fn input_stream<T>(
    device: &cpal::Device,
    config: &cpal::StreamConfig,
    buffer: Arc<Mutex<CaptureBuffer>>,
) -> Result<cpal::Stream>
where
    T: cpal::SizedSample,
    f32: cpal::FromSample<T>,
{
    let errors = buffer.clone();
    device
        .build_input_stream(
            config,
            move |data: &[T], _| buffer.lock().append(data),
            move |e| errors.lock().error = Some(format!("Microphone capture failed: {e}")),
            Some(Duration::from_secs(5)),
        )
        .map_err(|e| format!("Could not open microphone (check microphone permission): {e}"))
}
fn capture(
    id: String,
    microphone: Option<String>,
    cancel: CancelToken,
    stopping: CancelToken,
) -> Result<Capture> {
    if cancel.is_cancelled() {
        return Err("Recording was cancelled".into());
    }
    let host = cpal::default_host();
    let device = match microphone {
        Some(name) => host
            .input_devices()
            .map_err(|e| e.to_string())?
            .find(|d| d.name().is_ok_and(|n| n == name))
            .ok_or("Selected microphone is unavailable")?,
        None => host
            .default_input_device()
            .ok_or("No microphone is available")?,
    };
    let supported = device.default_input_config().map_err(|e| e.to_string())?;
    let config: cpal::StreamConfig = supported.clone().into();
    if config.channels == 0 || config.sample_rate.0 == 0 || config.sample_rate.0 > 192_000 {
        return Err("Unsupported microphone configuration".into());
    }
    let buffer = Arc::new(Mutex::new(CaptureBuffer {
        samples: Vec::with_capacity(config.sample_rate.0 as usize * MAX_SECONDS),
        rate: config.sample_rate.0,
        channels: config.channels as usize,
        overflow: false,
        error: None,
        stopping,
    }));
    let stream = match supported.sample_format() {
        cpal::SampleFormat::I8 => input_stream::<i8>(&device, &config, buffer.clone()),
        cpal::SampleFormat::I16 => input_stream::<i16>(&device, &config, buffer.clone()),
        cpal::SampleFormat::I32 => input_stream::<i32>(&device, &config, buffer.clone()),
        cpal::SampleFormat::I64 => input_stream::<i64>(&device, &config, buffer.clone()),
        cpal::SampleFormat::U8 => input_stream::<u8>(&device, &config, buffer.clone()),
        cpal::SampleFormat::U16 => input_stream::<u16>(&device, &config, buffer.clone()),
        cpal::SampleFormat::U32 => input_stream::<u32>(&device, &config, buffer.clone()),
        cpal::SampleFormat::U64 => input_stream::<u64>(&device, &config, buffer.clone()),
        cpal::SampleFormat::F32 => input_stream::<f32>(&device, &config, buffer.clone()),
        cpal::SampleFormat::F64 => input_stream::<f64>(&device, &config, buffer.clone()),
        _ => Err("Unsupported microphone sample format".into()),
    }?;
    if cancel.is_cancelled() {
        return Err("Recording was cancelled".into());
    }
    let began = Instant::now();
    let interim = InterimTranscript::new(config.sample_rate.0, began);
    stream.play().map_err(|e| e.to_string())?;
    Ok(Capture {
        id,
        stream: Some(stream),
        buffer,
        cancel,
        began,
        interim,
        #[cfg(feature = "qualification")]
        fixture: None,
    })
}

// Windowed sinc downsampling prevents high-frequency microphone noise aliasing
// into speech. This runs only on the native worker, not the realtime callback.
fn resample(samples: &[f32], rate: u32) -> Vec<f32> {
    let mut output = Vec::new();
    resample_into(samples, rate, &mut output);
    output
}
fn resample_into(samples: &[f32], rate: u32, output: &mut Vec<f32>) {
    output.clear();
    if rate == RATE as u32 {
        output.extend_from_slice(samples);
        return;
    }
    if samples.is_empty() || rate == 0 {
        return;
    }
    let ratio = rate as f64 / RATE as f64;
    let length = (samples.len() as f64 / ratio).floor() as usize;
    let cutoff = (RATE as f64 / rate as f64).min(1.0) * 0.94;
    let radius = (24.0 / cutoff).ceil() as isize;
    output.reserve(length);
    for index in 0..length {
        let position = index as f64 * ratio;
        let center = position.floor() as isize;
        let mut sum = 0.0;
        let mut weight_sum = 0.0;
        for offset in -radius..=radius {
            let source = center + offset;
            if source < 0 || source >= samples.len() as isize {
                continue;
            }
            let distance = position - source as f64;
            let x = std::f64::consts::PI * distance * cutoff;
            let sinc = if x.abs() < 1e-9 { 1.0 } else { x.sin() / x };
            let window =
                0.5 * (1.0 + (std::f64::consts::PI * distance / (radius as f64 + 1.0)).cos());
            let weight = sinc * window * cutoff;
            sum += samples[source as usize] as f64 * weight;
            weight_sum += weight;
        }
        output.push(if weight_sum.abs() > 1e-9 {
            (sum / weight_sum).clamp(-1.0, 1.0) as f32
        } else {
            0.0
        });
    }
}
fn has_speech(samples: &[f32]) -> bool {
    // Require at least 80 ms of audible frames; avoid hallucinations on silence.
    samples
        .chunks(320)
        .filter(|frame| frame.iter().map(|s| s * s).sum::<f32>() / frame.len() as f32 > 0.000_004)
        .take(4)
        .count()
        >= 4
}
fn infer(model: &Model, pcm: &[f32], cancel: &CancelToken) -> Result<String> {
    if cancel.is_cancelled() {
        return Err("Recording was cancelled".into());
    }
    if !has_speech(pcm) {
        return Ok(String::new());
    }
    let mut session = model.session().map_err(|e| e.to_string())?;
    infer_session(&mut session, pcm, cancel)
}
fn infer_session(session: &mut Session, pcm: &[f32], cancel: &CancelToken) -> Result<String> {
    if cancel.is_cancelled() {
        return Err("Recording was cancelled".into());
    }
    session.set_cancel_token(cancel);
    let result = session
        .run(pcm, &RunOptions::default())
        .map_err(|e| e.to_string())?;
    if cancel.is_cancelled() || session.was_aborted() {
        return Err("Recording was cancelled".into());
    }
    if session.was_truncated() {
        return Err(
            "Dictation exceeded this model's inference limit; record a shorter passage".into(),
        );
    }
    Ok(result.text.trim().to_owned())
}
fn native_worker(receiver: mpsc::Receiver<NativeCommand>, inner: Weak<Inner>, loader: Loader) {
    // Do not let native diagnostic output include recognized text/audio paths.
    transcribe_cpp::disable_logging();
    let catalog: Vec<CatalogModel> =
        match serde_json::from_str(include_str!("dictation-models.json")) {
            Ok(v) => v,
            Err(_) => return,
        };
    let mut loaded: Option<(PathBuf, Model)> = None;
    let mut recording: Option<Capture> = None;
    // Loads run on one loader thread at a time; only the newest Load or Unload
    // counts. A Load arriving while one runs waits as the single queued load
    // (replacing, and superseding, any earlier queued one), so a burst of
    // model changes runs at most two loads. A model loaded while recording is
    // installed once the recording ends.
    let mut load_generation: u64 = 0;
    let mut pending: Option<(PathBuf, Model, Reply<bool>)> = None;
    let mut loading = false;
    let mut queued: Option<QueuedLoad> = None;
    loop {
        if recording.is_none()
            && let Some((path, model, reply)) = pending.take()
        {
            loaded = Some((path, model));
            let _ = reply.send(Ok(true));
        }
        if let Some(capture) = recording.as_mut() {
            if capture.cancel.is_cancelled() {
                recording.take();
            } else {
                let stop = {
                    let buffer = capture.buffer.lock();
                    capture.began.elapsed() >= Duration::from_secs(MAX_SECONDS as u64)
                        || buffer.overflow
                        || buffer.error.is_some()
                };
                if stop {
                    capture.stop_input();
                }
            }
        }
        let command = match receiver.recv_timeout(Duration::from_millis(50)) {
            Ok(c) => c,
            Err(mpsc::RecvTimeoutError::Timeout) => {
                // Commands always win over another inference job. CPAL keeps
                // collecting during this bounded offline run, and cancellation
                // reaches the session directly rather than waiting in this FIFO.
                let active = recording.as_ref().is_some_and(|capture| {
                    inner.upgrade().is_some_and(|inner| {
                        transcript_is_active(&inner.recording.lock(), &capture.id)
                    })
                });
                if active
                    && let Some(capture) = recording.as_mut()
                    && capture.input_active()
                    && let Some((_, model)) = loaded.as_ref()
                {
                    match capture.interim.poll(&capture.buffer, model, &capture.cancel) {
                        Ok(Some(text)) => emit_transcript(&inner, &capture.id, text, None),
                        Ok(None) => {}
                        Err(error) => emit_transcript(
                            &inner,
                            &capture.id,
                            capture.interim.displayed.clone(),
                            Some(error),
                        ),
                    }
                }
                continue;
            }
            Err(_) => break,
        };
        match command {
            NativeCommand::Load { model, reply } => {
                load_generation += 1;
                if let Some((.., superseded)) = pending.take() {
                    let _ = superseded.send(Ok(false));
                }
                if let Some(superseded) = queued.take() {
                    let _ = superseded.reply.send(Ok(false));
                }
                if loaded.as_ref().is_some_and(|(path, _)| path == &model) {
                    let _ = reply.send(Ok(true));
                    continue;
                }
                let entry = model
                    .file_stem()
                    .and_then(|s| s.to_str())
                    .ok_or_else(|| "Invalid model path".to_string())
                    .and_then(|id| catalog.iter().find(|m| m.id == id).cloned().ok_or_else(|| "Unknown model".to_string()));
                match entry {
                    Err(error) => { let _ = reply.send(Err(error)); }
                    Ok(entry) => {
                        let load = QueuedLoad { generation: load_generation, model, entry, reply };
                        if loading { queued = Some(load); } else { loading = spawn_loader(&inner, loader, load); }
                    }
                }
            }
            NativeCommand::Loaded { generation, model, result, reply } => {
                loading = false;
                if generation != load_generation {
                    let _ = reply.send(Ok(false));
                } else {
                    match result {
                        Err(error) => { let _ = reply.send(Err(error)); }
                        Ok(native) if recording.is_some() => pending = Some((model, native, reply)),
                        Ok(native) => {
                            loaded = Some((model, native));
                            let _ = reply.send(Ok(true));
                        }
                    }
                }
                if let Some(next) = queued.take() {
                    loading = spawn_loader(&inner, loader, next);
                }
            }
            NativeCommand::Start {
                id,
                input,
                microphone,
                cancel,
                stopping,
                reply,
            } => {
                let result = (|| {
                    if recording.is_some() {
                        return Err("A recording is already active".into());
                    }
                    if cancel.is_cancelled() {
                        return Err("Recording was cancelled".into());
                    }
                    if loaded.is_none() {
                        return Err("Dictation model is not ready".into());
                    }
                    recording = Some(match input {
                        CaptureInput::Microphone => capture(id, microphone, cancel, stopping)?,
                        #[cfg(feature = "qualification")]
                        CaptureInput::Fixture(fixture) => capture_fixture(id, fixture, cancel, stopping)?,
                    });
                    Ok(())
                })();
                let _ = reply.send(result);
            }
            NativeCommand::Stop { id, requested, reply } => {
                let result = if recording.as_ref().is_some_and(|r| r.id == id) {
                    match recording.take() {
                        Some(mut capture) => {
                            capture.stop_input();
                            let mut buffer = capture.buffer.lock();
                            if let Some(error) = buffer.error.take() {
                                Err(error)
                            } else if buffer.overflow
                                || requested.duration_since(capture.began)
                                    >= Duration::from_secs(MAX_SECONDS as u64)
                            {
                                Err(
                                    "Dictation is limited to two minutes; record a shorter passage"
                                        .into(),
                                )
                            } else {
                                let rate = buffer.rate;
                                let samples = std::mem::take(&mut buffer.samples);
                                drop(buffer);
                                let pcm = resample(&samples, rate);
                                // Release the provisional session before allocating
                                // the final full-recording inference session.
                                capture.interim.session.take();
                                match loaded.as_ref() {
                                    Some((_, model)) => infer(model, &pcm, &capture.cancel),
                                    None => Err("No dictation model is loaded".into()),
                                }
                            }
                        }
                        None => Err("Recording is no longer active".into()),
                    }
                } else {
                    Err("Recording is no longer active".into())
                };
                let _ = reply.send(result);
            }
            NativeCommand::Cancel(id) => {
                if recording.as_ref().is_some_and(|r| r.id == id) {
                    recording.take();
                }
            }
            NativeCommand::Unload(reply) => {
                load_generation += 1;
                if let Some((.., superseded)) = pending.take() {
                    let _ = superseded.send(Ok(false));
                }
                if let Some(superseded) = queued.take() {
                    let _ = superseded.reply.send(Ok(false));
                }
                recording.take();
                loaded.take();
                let _ = reply.send(Ok(()));
            }
            NativeCommand::Microphones(reply) => {
                let result = cpal::default_host()
                    .input_devices()
                    .map_err(|e| e.to_string())
                    .map(|devices| {
                        let mut names: Vec<String> =
                            devices.filter_map(|d| d.name().ok()).collect();
                        names.sort();
                        names.dedup();
                        names
                    });
                let _ = reply.send(result);
            }
            NativeCommand::Shutdown => break,
        }
    }
}

/// A model load waiting for, or running on, the single loader thread.
struct QueuedLoad {
    generation: u64,
    model: PathBuf,
    entry: CatalogModel,
    reply: Reply<bool>,
}

/// Starts `load` on a loader thread, which reports back as `Loaded`.
/// Verification hashes the whole file and loading maps it: both stay off the
/// native worker, which keeps answering Start. Whether a load is now running;
/// if the thread can't start, dropping `load` fails its caller's reply.
fn spawn_loader(inner: &Weak<Inner>, loader: Loader, load: QueuedLoad) -> bool {
    let Some(sender) = inner.upgrade().map(|inner| inner.sender.clone()) else {
        let _ = load.reply.send(Err("Dictation is shutting down".into()));
        return false;
    };
    let spawned = std::thread::Builder::new().name("noli-dictation-load".into()).spawn(move || {
        let QueuedLoad { generation, model, entry, reply } = load;
        let result = loader(&model, &entry);
        let _ = sender.send(NativeCommand::Loaded { generation, model, result, reply });
    });
    if spawned.is_err() {
        tracing::warn!("Dictation model loader could not start");
        return false;
    }
    true
}

fn main_window(window: &tauri::WebviewWindow) -> Result<()> {
    if window.label() == "main" {
        Ok(())
    } else {
        Err("Dictation is available only from Noli's main window".into())
    }
}
#[tauri::command]
pub fn dictation_status(
    window: tauri::WebviewWindow,
    state: tauri::State<'_, DictationState>,
) -> Result<Status> {
    main_window(&window)?;
    Ok(state.status())
}
#[tauri::command]
pub async fn dictation_configure(
    window: tauri::WebviewWindow,
    state: tauri::State<'_, DictationState>,
    enabled: Option<bool>,
    model_id: Option<String>,
    microphone: Option<String>,
) -> Result<Status> {
    main_window(&window)?;
    state.configure(enabled, model_id, microphone).await
}
#[tauri::command]
pub async fn dictation_delete(
    window: tauri::WebviewWindow,
    state: tauri::State<'_, DictationState>,
    model_id: String,
) -> Result<Status> {
    main_window(&window)?;
    state.delete(model_id).await
}
#[tauri::command]
pub async fn dictation_cancel_download(
    window: tauri::WebviewWindow,
    state: tauri::State<'_, DictationState>,
) -> Result<Status> {
    main_window(&window)?;
    // Cancellation is acknowledged at once; the task stops at its next chunk
    // and its partial file is removed with it.
    let config = state.0.config.lock().await;
    state.cancel_download();
    drop(config);
    state.emit();
    Ok(state.status())
}
#[tauri::command]
pub async fn dictation_microphones(
    window: tauri::WebviewWindow,
    state: tauri::State<'_, DictationState>,
) -> Result<Vec<String>> {
    main_window(&window)?;
    let (reply, result) = tokio::sync::oneshot::channel();
    state
        .0
        .sender
        .send(NativeCommand::Microphones(reply))
        .map_err(|e| e.to_string())?;
    result.await.map_err(|e| e.to_string())?
}
#[tauri::command]
pub async fn dictation_start(
    window: tauri::WebviewWindow,
    state: tauri::State<'_, DictationState>,
    recording_id: String,
) -> Result<()> {
    main_window(&window)?;
    state.start(recording_id).await
}
#[derive(Debug, Serialize)]
pub struct StopResult {
    pub text: String,
}
#[tauri::command]
pub async fn dictation_stop(
    window: tauri::WebviewWindow,
    state: tauri::State<'_, DictationState>,
    recording_id: String,
) -> Result<StopResult> {
    main_window(&window)?;
    state
        .stop(recording_id)
        .await
        .map(|text| StopResult { text })
}
#[tauri::command]
pub fn dictation_cancel(
    window: tauri::WebviewWindow,
    state: tauri::State<'_, DictationState>,
    recording_id: String,
) -> Result<()> {
    main_window(&window)?;
    state.cancel(&recording_id)
}

/// Headless native inference for an explicitly supplied local audio file.
/// Intended for fixture-driven integration checks; it never accesses a microphone.
pub fn transcribe_file(model_path: &Path, audio_path: &Path) -> Result<String> {
    let (mono, rate) = decode_file(audio_path)?;
    let pcm = resample(&mono, rate);
    transcribe_cpp::disable_logging();
    let model = Model::load(model_path).map_err(|e| e.to_string())?;
    infer(&model, &pcm, &CancelToken::new())
}

/// Replay real audio through the recording worker's interim cadence and pipeline.
/// The supplied callback, unlike production logging, may display recognized text.
/// Audio arrives concurrently in realtime-sized frames, even while inference runs.
pub fn transcribe_file_live(
    model_path: &Path,
    audio_path: &Path,
    mut update: impl FnMut(TranscriptUpdate),
) -> Result<String> {
    let (mono, rate) = decode_file(audio_path)?;
    transcribe_cpp::disable_logging();
    let model = Model::load(model_path).map_err(|e| e.to_string())?;
    let cancel = CancelToken::new();
    let recording_id = uuid::Uuid::now_v7().to_string();
    let began = Instant::now();
    let mut interim = InterimTranscript::new(rate, began);
    let buffer = Mutex::new(CaptureBuffer {
        samples: Vec::with_capacity(mono.len()),
        rate,
        channels: 1,
        overflow: false,
        error: None,
        stopping: CancelToken::new(),
    });
    let finished = std::sync::atomic::AtomicBool::new(false);
    std::thread::scope(|scope| -> Result<()> {
        scope.spawn(|| {
            let frame = (rate as usize / 50).max(1);
            for (index, samples) in mono.chunks(frame).enumerate() {
                let due = began + Duration::from_secs_f64((index + 1) as f64 / 50.0);
                std::thread::sleep(due.saturating_duration_since(Instant::now()));
                buffer.lock().append(samples);
            }
            finished.store(true, std::sync::atomic::Ordering::Release);
        });
        while !finished.load(std::sync::atomic::Ordering::Acquire) {
            std::thread::sleep(Duration::from_millis(50));
            if let Some(text) = interim.poll(&buffer, &model, &cancel)? {
                update(TranscriptUpdate {
                    recording_id: recording_id.clone(),
                    text,
                    error: None,
                });
            }
        }
        Ok(())
    })?;
    // As with Stop, return one fresh whole-recording hypothesis, not a concatenation
    // of the provisional windows. The caller replaces rather than appends this.
    interim.session.take();
    let pcm = resample(&mono, rate);
    infer(&model, &pcm, &cancel)
}

fn decode_file(audio_path: &Path) -> Result<(Vec<f32>, u32)> {
    use symphonia::core::{
        codecs::audio::AudioDecoderOptions,
        formats::{FormatOptions, TrackType, probe::Hint},
        io::MediaSourceStream,
        meta::MetadataOptions,
    };
    let source = noli_platform::fs::open(audio_path).map_err(|e| e.to_string())?;
    let stream = MediaSourceStream::new(Box::new(source), Default::default());
    let mut hint = Hint::new();
    if let Some(ext) = audio_path.extension().and_then(|e| e.to_str()) {
        hint.with_extension(ext);
    }
    let mut format = symphonia::default::get_probe()
        .probe(
            &hint,
            stream,
            FormatOptions::default(),
            MetadataOptions::default(),
        )
        .map_err(|e| e.to_string())?;
    let track = format
        .default_track(TrackType::Audio)
        .ok_or("Audio has no default track")?;
    let track_id = track.id;
    let params = track
        .codec_params
        .as_ref()
        .and_then(|p| p.audio())
        .ok_or("Audio track has no codec parameters")?;
    let mut decoder = symphonia::default::get_codecs()
        .make_audio_decoder(params, &AudioDecoderOptions::default())
        .map_err(|e| e.to_string())?;
    let mut mono = Vec::new();
    let mut rate = None;
    let mut converted = Vec::<f32>::new();
    loop {
        let packet = match format.next_packet() {
            Ok(Some(p)) => p,
            Ok(None) => break,
            Err(e) => return Err(e.to_string()),
        };
        if packet.track_id != track_id {
            continue;
        }
        let decoded = decoder.decode(&packet).map_err(|e| e.to_string())?;
        let spec = decoded.spec();
        let channels = spec.channels().count();
        if channels == 0 || channels > 32 || spec.rate() < 8000 || spec.rate() > 192_000 {
            return Err("Unsupported audio configuration".into());
        }
        if rate.is_some_and(|r| r != spec.rate()) {
            return Err("Audio sample rate changed".into());
        }
        rate = Some(spec.rate());
        decoded.copy_to_vec_interleaved(&mut converted);
        for frame in converted.chunks_exact(channels) {
            let value = frame.iter().sum::<f32>() / frame.len() as f32;
            mono.push(if value.is_finite() {
                value.clamp(-1.0, 1.0)
            } else {
                0.0
            });
        }
        if mono.len() > spec.rate() as usize * MAX_SECONDS {
            return Err("Audio fixture exceeds two minutes".into());
        }
    }
    Ok((mono, rate.ok_or("Audio contains no samples")?))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(feature = "qualification")]
    fn audio_fixture() -> PathBuf {
        PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/tone.flac")
    }

    #[cfg(feature = "qualification")]
    #[tokio::test]
    async fn qualification_fixture_frames_obey_the_real_stop_gate() {
        let fixture = FixtureInput::decode(&audio_fixture()).unwrap();
        let progress = fixture.progress.clone();
        let stopping = CancelToken::new();
        let mut capture = capture_fixture(
            uuid::Uuid::now_v7().to_string(), fixture, CancelToken::new(), stopping.clone(),
        ).unwrap();
        assert!(capture.stream.is_none(), "fixture capture has no CPAL stream");
        assert!(capture.input_active());
        tokio::time::timeout(Duration::from_secs(5), async {
            while progress.samples.load(std::sync::atomic::Ordering::Acquire) == 0 {
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
        }).await.expect("the real audio feeder advances");
        stopping.cancel();
        capture.stop_input();
        let samples = capture.buffer.lock().samples.len();
        assert!(samples > 0 && samples <= progress.total_samples);
        tokio::time::sleep(Duration::from_millis(60)).await;
        assert_eq!(capture.buffer.lock().samples.len(), samples, "no post-stop audio");
        assert!(!capture.input_active());
    }

    #[cfg(feature = "qualification")]
    #[test]
    fn qualification_fixture_never_starts_with_a_cancelled_token() {
        let cancelled = CancelToken::new();
        cancelled.cancel();
        let result = capture_fixture(
            uuid::Uuid::now_v7().to_string(), FixtureInput::decode(&audio_fixture()).unwrap(),
            cancelled, CancelToken::new(),
        );
        assert_eq!(result.err().as_deref(), Some("Recording was cancelled"));
    }

    /// Real pinned model download/load and the production worker, no recognizer
    /// mock. Opt-in because it uses the network and native inference.
    #[cfg(feature = "qualification")]
    #[tokio::test]
    #[ignore = "downloads the pinned 35 MB Moonshine Tiny model into a temporary directory"]
    async fn qualification_real_worker_stops_publishes_and_cancels_without_a_microphone() {
        let directory = tempfile::tempdir().unwrap();
        let state = DictationState::new(None, directory.path().to_owned()).unwrap();
        state.qualification_operation("prepare", None, None, None).await.unwrap();
        tokio::time::timeout(Duration::from_secs(300), async {
            loop {
                let status = state.status();
                assert!(status.error.is_none(), "native model preparation failed: {:?}", status.error);
                if status.active_model.as_deref() == Some("moonshine-tiny") { break; }
                tokio::time::sleep(Duration::from_millis(50)).await;
            }
        }).await.expect("the pinned model becomes active");
        let id = uuid::Uuid::now_v7().to_string();
        let started = state.qualification_operation(
            "start", Some(id.clone()), Some(audio_fixture()), None,
        ).await.unwrap();
        assert_eq!(started["recordingId"], id);
        assert_eq!(started["currentModel"], "moonshine-tiny");
        assert!(started["fixtureBytes"].as_u64().unwrap() > 0);
        assert!(started["fixtureSamples"].as_u64().unwrap() > 0);
        tokio::time::timeout(Duration::from_secs(10), async {
            loop {
                let snapshot = state.qualification_operation("status", None, None, None).await.unwrap();
                if snapshot["recording"]["input_finished"] == true { break; }
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
        }).await.expect("fixture playback completes");
        // Call the actual invoke's state method, not the qualification wrapper.
        let text = state.stop(id).await.unwrap();
        let stopped = state.qualification_operation("status", None, None, None).await.unwrap();
        assert!(stopped["active_recording"].is_null());
        assert_eq!(stopped["recording"]["phase"], "completed");
        assert_eq!(stopped["recording"]["text"], text);
        let cancelled_id = uuid::Uuid::now_v7().to_string();
        state.qualification_operation(
            "start", Some(cancelled_id.clone()), Some(audio_fixture()), None,
        ).await.unwrap();
        state.cancel(&cancelled_id).unwrap();
        let cancelled = state.qualification_operation("status", None, None, None).await.unwrap();
        assert!(cancelled["active_recording"].is_null());
        assert_eq!(cancelled["recording"]["phase"], "cancelled");
        assert!(cancelled["recording"]["text"].is_null());
        tokio::time::sleep(Duration::from_millis(60)).await;
        let later = state.qualification_operation("status", None, None, None).await.unwrap();
        assert_eq!(later["recording"]["transcript_revisions"], cancelled["recording"]["transcript_revisions"]);
        assert!(later["recording"]["text"].is_null(), "cancel publishes no final result");
        assert!(state.stop(cancelled_id.clone()).await.is_err());
        assert_eq!(state.qualification_operation(
            "start", Some(cancelled_id), Some(audio_fixture()), None,
        ).await.unwrap_err(), "Recording was cancelled");
        state.shutdown();
    }

    fn fixture_state(selected: &str, installed: impl Fn(&str) -> bool) -> (DictationState, mpsc::Receiver<NativeCommand>, tempfile::TempDir) {
        let directory = tempfile::tempdir().unwrap();
        let catalog: Vec<CatalogModel> = serde_json::from_str(include_str!("dictation-models.json")).unwrap();
        let models = catalog.iter().map(|m| ModelStatus {
            id: m.id.clone(), name: m.name.clone(), languages: m.languages.clone(), download_bytes: m.size_bytes,
            installed_bytes: if installed(&m.id) { m.size_bytes } else { 0 }, installed: installed(&m.id),
            license: m.license.clone(), source_url: m.source_url.clone(),
            base_model: m.base_model.clone(), attribution: m.attribution.clone(), license_url: m.license_url.clone(),
        }).collect();
        let status = Status {
            enabled: true, selected_model: Some(selected.into()), active_model: installed(selected).then(|| selected.into()),
            microphone: None, models, download: None, error: None,
        };
        let (sender, worker) = mpsc::channel();
        let state = DictationState::build(None, directory.path().into(), catalog, status, sender);
        (state, worker, directory)
    }

    fn other_model() -> String {
        let catalog: Vec<CatalogModel> = serde_json::from_str(include_str!("dictation-models.json")).unwrap();
        catalog.iter().find(|m| m.id != DEFAULT_MODEL).unwrap().id.clone()
    }

    /// Held by the test loader until released, standing in for a slow verify
    /// and model load.
    static LOAD_GATE: Mutex<Option<mpsc::Receiver<()>>> = Mutex::new(None);
    fn gated_loader(_: &Path, _: &CatalogModel) -> Result<Model> {
        let gate = LOAD_GATE.lock().take();
        if let Some(gate) = gate { let _ = gate.recv(); }
        Err("fixture model".into())
    }

    /// PERFORMANCE.md sections 1/3, on the production worker and its FIFO: a
    /// model load in progress never delays a Start the worker must answer,
    /// and a load superseded meanwhile never activates.
    #[tokio::test]
    async fn the_native_worker_answers_start_while_a_model_loads() {
        let (state, worker, _directory) = fixture_state(DEFAULT_MODEL, |_| true);
        let inner = Arc::downgrade(&state.0);
        std::thread::spawn(move || native_worker(worker, inner, gated_loader));
        let (release, gate) = mpsc::channel();
        *LOAD_GATE.lock() = Some(gate);
        let configuring = tokio::spawn({
            let state = state.clone();
            async move { state.configure(None, Some(other_model()), None).await }
        });
        while LOAD_GATE.lock().is_some() { tokio::time::sleep(Duration::from_millis(5)).await; }
        // The loader is held. Start is still answered by the worker itself
        // (no model was ever installed in this fixture, so it is "not ready").
        let started = tokio::time::timeout(Duration::from_secs(5), state.start(uuid::Uuid::now_v7().to_string())).await
            .expect("start must not wait behind a model load");
        assert_eq!(started.unwrap_err(), "Dictation model is not ready");
        assert!(!configuring.is_finished(), "configure is still waiting on its load");
        // Disabling supersedes the held load; once released it never activates.
        tokio::time::timeout(Duration::from_secs(5), state.configure(Some(false), None, None)).await
            .expect("disabling does not wait for the held load").unwrap();
        release.send(()).unwrap();
        configuring.await.unwrap().unwrap();
        assert_eq!(state.status().active_model, None);
        assert!(state.status().error.is_none(), "a superseded load reports nothing");
        state.shutdown();
    }

    /// Answers native commands as an always-successful worker, recording them.
    fn fake_worker(worker: mpsc::Receiver<NativeCommand>) -> Arc<Mutex<Vec<String>>> {
        let seen = Arc::new(Mutex::new(Vec::new()));
        let log = Arc::clone(&seen);
        std::thread::spawn(move || {
            while let Ok(command) = worker.recv() {
                match command {
                    NativeCommand::Load { model, reply } => {
                        log.lock().push(format!("load {}", model.file_stem().unwrap().to_string_lossy()));
                        let _ = reply.send(Ok(true));
                    }
                    NativeCommand::Unload(reply) => { log.lock().push("unload".into()); let _ = reply.send(Ok(())); }
                    NativeCommand::Shutdown => break,
                    _ => {}
                }
            }
        });
        seen
    }

    /// A cancelled download in its final rename keeps ownership until it
    /// ends: it publishes no progress, error or activation, and a delete waits
    /// for it, so the deleted model is never recreated.
    #[tokio::test]
    async fn a_retiring_download_can_neither_publish_nor_recreate_a_deleted_model() {
        let other = other_model();
        let (state, worker, directory) = fixture_state(DEFAULT_MODEL, |id| id == other);
        let commands = fake_worker(worker);
        let (release, persist) = tokio::sync::oneshot::channel::<()>();
        let marker = directory.path().join("persisted");
        let model = state.model(DEFAULT_MODEL).unwrap();
        state.spawn_download(model, move |state, model, _cancelled, _generation| async move {
            // Cancellation cannot stop the final fsync and rename.
            let _ = persist.await;
            fs::write(state.path(&model.id), b"model").unwrap();
            fs::write(marker, b"").unwrap();
            Ok(true)
        });
        // Replaced by a configure, which never waits for it.
        tokio::time::timeout(Duration::from_secs(5), state.configure(None, Some(other.clone()), None)).await
            .expect("configure does not join a download").unwrap();
        assert!(state.status().download.is_none());
        let deleting = tokio::spawn({
            let state = state.clone();
            async move { state.delete(DEFAULT_MODEL.into()).await }
        });
        tokio::time::sleep(Duration::from_millis(50)).await;
        assert!(!deleting.is_finished(), "delete waits for the retiring download");
        release.send(()).unwrap();
        deleting.await.unwrap().unwrap();
        assert!(directory.path().join("persisted").exists(), "the retiring download did persist");
        assert!(!state.path(DEFAULT_MODEL).exists(), "delete removed it afterwards");
        let status = state.status();
        assert!(!status.models.iter().any(|m| m.id == DEFAULT_MODEL && m.installed));
        assert!(status.download.is_none() && status.error.is_none());
        assert_eq!(status.active_model.as_deref(), Some(other.as_str()));
        assert!(!commands.lock().iter().any(|command| command == &format!("load {DEFAULT_MODEL}")), "the stale download never activated");
        state.shutdown();
    }

    /// #241: a configure that passed its shutdown check before an abandoned
    /// startup shut dictation down resumes at `begin_download`. It must
    /// register no download and run no fetch.
    #[tokio::test]
    async fn a_download_begun_after_shutdown_never_fetches() {
        let (state, worker, _directory) = fixture_state(DEFAULT_MODEL, |_| false);
        let _commands = fake_worker(worker);
        state.shutdown();
        let fetched = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let model = state.model(DEFAULT_MODEL).unwrap();
        state.spawn_download(model, {
            let fetched = Arc::clone(&fetched);
            move |_, _, _, _| async move {
                fetched.store(true, std::sync::atomic::Ordering::SeqCst);
                Ok(false)
            }
        });
        tokio::time::sleep(Duration::from_millis(50)).await;
        assert!(!fetched.load(std::sync::atomic::Ordering::SeqCst), "no download task ran");
        assert!(state.status().download.is_none());
        assert!(state.0.download.lock().is_none(), "no download job was registered");
    }

    /// #241: a download task that starts after shutdown makes no HTTP request.
    #[tokio::test]
    async fn a_stopped_download_returns_before_any_request() {
        let (state, worker, _directory) = fixture_state(DEFAULT_MODEL, |_| false);
        let _commands = fake_worker(worker);
        state.shutdown();
        let (_cancel, cancelled) = tokio::sync::watch::channel(false);
        let model = state.model(DEFAULT_MODEL).unwrap();
        let outcome = tokio::time::timeout(Duration::from_secs(1), state.download_model(&model, cancelled, 0)).await;
        assert_eq!(outcome, Ok(Ok(false)));
    }

    /// A gated loader that counts calls and concurrency, standing in for slow
    /// verification and model loads.
    struct Burst {
        released: Mutex<bool>,
        wake: parking_lot::Condvar,
        calls: std::sync::atomic::AtomicUsize,
        running: std::sync::atomic::AtomicUsize,
        most: std::sync::atomic::AtomicUsize,
    }
    static BURST: Burst = Burst {
        released: Mutex::new(false), wake: parking_lot::Condvar::new(),
        calls: std::sync::atomic::AtomicUsize::new(0), running: std::sync::atomic::AtomicUsize::new(0),
        most: std::sync::atomic::AtomicUsize::new(0),
    };
    fn burst_loader(_: &Path, entry: &CatalogModel) -> Result<Model> {
        use std::sync::atomic::Ordering::SeqCst;
        BURST.calls.fetch_add(1, SeqCst);
        let running = BURST.running.fetch_add(1, SeqCst) + 1;
        BURST.most.fetch_max(running, SeqCst);
        let mut released = BURST.released.lock();
        while !*released { BURST.wake.wait(&mut released); }
        drop(released);
        BURST.running.fetch_sub(1, SeqCst);
        Err(format!("loaded {}", entry.id))
    }

    /// A burst of model changes runs one load at a time and coalesces to the
    /// newest selection: at most the running load plus the newest one, while
    /// the worker keeps answering Start and every superseded change returns.
    #[tokio::test]
    async fn model_change_bursts_load_one_at_a_time_and_only_the_newest() {
        use std::sync::atomic::Ordering::SeqCst;
        let other = other_model();
        let (state, worker, _directory) = fixture_state(DEFAULT_MODEL, |_| true);
        let inner = Arc::downgrade(&state.0);
        std::thread::spawn(move || native_worker(worker, inner, burst_loader));
        let first = tokio::spawn({
            let (state, other) = (state.clone(), other.clone());
            async move { state.configure(None, Some(other), None).await }
        });
        while BURST.calls.load(SeqCst) == 0 { tokio::time::sleep(Duration::from_millis(5)).await; }
        // Twenty more changes while the first load is held.
        let mut superseded = Vec::new();
        for n in 0..20 {
            let model = if n % 2 == 0 { DEFAULT_MODEL.to_owned() } else { other.clone() };
            let state = state.clone();
            superseded.push(tokio::spawn(async move { state.configure(None, Some(model), None).await }));
        }
        let newest = superseded.pop().unwrap();
        for change in superseded {
            tokio::time::timeout(Duration::from_secs(5), change).await
                .expect("a superseded change returns while a load is held").unwrap().unwrap();
        }
        tokio::time::timeout(Duration::from_secs(5), state.start(uuid::Uuid::now_v7().to_string())).await
            .expect("the worker answers Start while a load is held").unwrap_err();
        *BURST.released.lock() = true;
        BURST.wake.notify_all();
        first.await.unwrap().unwrap();
        newest.await.unwrap().unwrap();
        assert_eq!(BURST.calls.load(SeqCst), 2, "the held load and the newest selection only");
        assert_eq!(BURST.most.load(SeqCst), 1, "never two loads at once");
        assert_eq!(state.status().error.as_deref(), Some(format!("loaded {other}").as_str()), "the newest selection was the one loaded");
        state.shutdown();
    }

    /// Cancelled downloads that have finished are reclaimed by their task's
    /// completion, with no delete awaiting them; unfinished ones stay tracked.
    #[tokio::test]
    async fn finished_cancelled_downloads_are_reclaimed_without_a_delete() {
        let (state, worker, _directory) = fixture_state(DEFAULT_MODEL, |_| false);
        fake_worker(worker);
        let model = state.model(DEFAULT_MODEL).unwrap();
        let (release, held) = tokio::sync::oneshot::channel::<()>();
        state.spawn_download(model.clone(), move |_, _, _, _| async move { let _ = held.await; Ok(false) });
        state.cancel_download();
        for _ in 0..20 {
            state.spawn_download(model.clone(), |_, _, _, _| async { Ok(false) });
            state.cancel_download();
        }
        assert!(state.0.retiring.lock().len() > 1);
        tokio::time::timeout(Duration::from_secs(5), async {
            while state.0.retiring.lock().len() > 1 {
                tokio::time::sleep(Duration::from_millis(5)).await;
                state.cancel_download();
            }
        }).await.expect("finished downloads are reclaimed");
        assert_eq!(state.0.retiring.lock().len(), 1, "the unfinished download stays protected");
        release.send(()).unwrap();
        state.await_retired_downloads().await;
        assert!(state.0.retiring.lock().is_empty());
        state.shutdown();
    }

    /// A delete cancelled while waiting for a retiring download must not drop
    /// it: the next delete still waits, so the model is never recreated.
    #[tokio::test]
    async fn an_aborted_delete_keeps_retiring_downloads_tracked() {
        let other = other_model();
        let (state, worker, directory) = fixture_state(DEFAULT_MODEL, |id| id == other);
        fake_worker(worker);
        let (release, persist) = tokio::sync::oneshot::channel::<()>();
        let marker = directory.path().join("persisted");
        let model = state.model(DEFAULT_MODEL).unwrap();
        state.spawn_download(model, move |state, model, _cancelled, _generation| async move {
            let _ = persist.await;
            fs::write(state.path(&model.id), b"model").unwrap();
            fs::write(marker, b"").unwrap();
            Ok(true)
        });
        state.configure(None, Some(other.clone()), None).await.unwrap();
        let aborted = tokio::spawn({
            let state = state.clone();
            async move { state.delete(DEFAULT_MODEL.into()).await }
        });
        tokio::time::sleep(Duration::from_millis(50)).await;
        aborted.abort();
        assert!(aborted.await.unwrap_err().is_cancelled());
        let deleting = tokio::spawn({
            let state = state.clone();
            async move { state.delete(DEFAULT_MODEL.into()).await }
        });
        tokio::time::sleep(Duration::from_millis(50)).await;
        assert!(!deleting.is_finished(), "the second delete still waits for the retiring download");
        release.send(()).unwrap();
        deleting.await.unwrap().unwrap();
        assert!(directory.path().join("persisted").exists());
        assert!(!state.path(DEFAULT_MODEL).exists(), "the model is not recreated after delete");
        state.shutdown();
    }
    #[test]
    fn cancellation_before_start_cannot_resurrect_capture() {
        let id = uuid::Uuid::now_v7().to_string();
        let mut cancelled = HashSet::new();
        cancelled.insert(id.clone());
        let mut recording = None;
        assert!(reserve_recording(&mut recording, &cancelled, &id, CancelToken::new()).is_err());
        assert!(recording.is_none());
    }
    #[test]
    fn cancellation_after_reservation_reaches_native_token() {
        let mut recording = None;
        let token = CancelToken::new();
        reserve_recording(&mut recording, &HashSet::new(), "fixture", token.clone()).unwrap();
        assert!(
            reserve_recording(&mut recording, &HashSet::new(), "other", CancelToken::new())
                .is_err()
        );
        recording.take().unwrap().cancel.cancel();
        assert!(token.is_cancelled());
    }
    #[test]
    fn transcript_events_require_active_matching_non_stopping_recording() {
        let mut recording = None;
        let cancel = CancelToken::new();
        reserve_recording(&mut recording, &HashSet::new(), "fixture", cancel.clone()).unwrap();
        assert!(transcript_is_active(&recording, "fixture"));
        assert!(!transcript_is_active(&recording, "other"));
        recording.as_mut().unwrap().stopping.cancel();
        assert!(!transcript_is_active(&recording, "fixture"));
        recording.as_mut().unwrap().stopping = CancelToken::new();
        cancel.cancel();
        assert!(!transcript_is_active(&recording, "fixture"));
        assert!(!transcript_is_active(&None, "fixture"));
    }
    #[test]
    fn interim_revisions_replace_current_window_and_preserve_previous_text() {
        let now = Instant::now();
        let mut interim = InterimTranscript::new(RATE as u32, now);
        assert!(!interim.due(now));
        assert!(!interim.due(now + INTERIM_INTERVAL - Duration::from_millis(1)));
        assert!(interim.due(now + INTERIM_INTERVAL));
        assert_eq!(interim.apply_hypothesis("Turn", RATE, false, false).as_deref(), Some("Turn"));
        assert_eq!(interim.apply_hypothesis("Turn left.", RATE * 2, false, false).as_deref(), Some("Turn left."));
        assert!(interim.apply_hypothesis("Turn left.", RATE * 3, false, false).is_none());
        interim.apply_hypothesis("Turn left.", RATE * INTERIM_SECONDS, true, true);
        assert_eq!(interim.start, RATE * INTERIM_SECONDS);
        assert_eq!(interim.apply_hypothesis("Then stop.", RATE * 2, false, false).as_deref(), Some("Turn left. Then stop."));
        assert_eq!(interim.apply_hypothesis("", RATE * 3, false, false).as_deref(), Some("Turn left."));
    }
    #[test]
    fn bounded_windows_keep_overlap_and_inference_snapshot_unlocked() {
        let mut interim = InterimTranscript::new(RATE as u32, Instant::now());
        let buffer = Mutex::new(CaptureBuffer {
            samples: vec![0.1; RATE * 60],
            rate: RATE as u32,
            channels: 1,
            overflow: false,
            error: None,
            stopping: CancelToken::new(),
        });
        assert!(interim.snapshot(&buffer));
        assert_eq!(interim.source.len(), RATE * INTERIM_SECONDS);
        assert!(buffer.try_lock().is_some());
        interim.apply_hypothesis("Keep recording without a pause.", interim.source.len(), true, false);
        assert_eq!(interim.start, RATE * (INTERIM_SECONDS - INTERIM_OVERLAP_SECONDS));
        assert!(interim.snapshot(&buffer));
        assert_eq!(interim.source.len(), RATE * INTERIM_SECONDS);
        assert_eq!(interim.apply_hypothesis("WITHOUT A PAUSE, and keep going.", RATE * 4, false, false).as_deref(), Some("Keep recording without a pause. and keep going."));
    }
    #[test]
    fn overlap_merging_respects_unicode_and_repeated_words() {
        assert_eq!(join_overlap("Hello brave world.", "Brave world, again."), "Hello brave world. again.");
        assert_eq!(join_overlap("Say go go", "go go now"), "Say go go now");
        assert_eq!(join_text("Say go", "go now"), "Say go go now");
        assert_eq!(join_overlap("请继续录音直到结束", "继续录音直到结束然后停止"), "请继续录音直到结束 然后停止");
        assert_eq!(join_overlap("résumé déjà", "DÉJÀ ready"), "résumé déjà ready");
    }
    #[test]
    fn window_seams_prefer_audible_pause_over_mid_word_cut() {
        let mut samples = vec![0.1; RATE * INTERIM_SECONDS];
        assert!(pause_boundary(&samples, RATE as u32).is_none());
        let quiet_start = RATE * 10;
        let quiet_end = quiet_start + RATE / 4;
        samples[quiet_start..quiet_end].fill(0.0);
        let boundary = pause_boundary(&samples, RATE as u32).unwrap();
        assert!(boundary >= quiet_start + RATE / 5 && boundary <= quiet_end);
        assert!(!has_speech(&samples[quiet_start..quiet_end]));
    }
    fn empty_status() -> Status {
        Status {
            enabled: false,
            selected_model: None,
            active_model: None,
            microphone: None,
            models: vec![],
            download: None,
            error: None,
        }
    }
    #[test]
    fn deleting_active_model_persists_disabled_without_selection() {
        let directory = tempfile::tempdir().unwrap();
        let mut status = empty_status();
        status.configure(Some(true), None, Some("Studio microphone".into()));
        assert_eq!(status.selected_model.as_deref(), Some(DEFAULT_MODEL));
        status.active_model = status.selected_model.clone();
        // A pending replacement must not trigger another download after active deletion.
        status.configure(None, Some("moonshine-tiny".into()), None);
        status.deleting(DEFAULT_MODEL);
        persist_settings(directory.path(), &status).unwrap();
        let saved: Settings =
            serde_json::from_slice(&fs::read(directory.path().join("settings.json")).unwrap())
                .unwrap();
        assert!(!saved.enabled);
        assert!(saved.selected_model.is_none());
        assert_eq!(saved.microphone.as_deref(), Some("Studio microphone"));
    }
    #[test]
    fn inactive_deletion_preserves_selection_and_default_microphone_clear() {
        let mut status = empty_status();
        status.configure(
            Some(true),
            Some("moonshine-tiny".into()),
            Some("USB".into()),
        );
        status.deleting("whisper-small");
        assert!(status.enabled);
        assert_eq!(status.selected_model.as_deref(), Some("moonshine-tiny"));
        status.configure(None, None, Some(String::new()));
        assert!(status.microphone.is_none());
    }
    #[test]
    fn cancelled_partial_download_removes_only_temporary_storage() {
        let directory = tempfile::tempdir().unwrap();
        let installed = directory.path().join("installed.gguf");
        fs::write(&installed, b"installed").unwrap();
        {
            let mut partial = tempfile::NamedTempFile::new_in(directory.path()).unwrap();
            partial.write_all(b"incomplete model").unwrap();
            let path = partial.path().to_owned();
            drop(partial);
            assert!(!path.exists());
        }
        assert_eq!(fs::read(&installed).unwrap(), b"installed");
    }
    #[test]
    fn installed_artifact_verification_detects_real_corruption() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("fixture.gguf");
        let content = b"known model fixture";
        fs::write(&path, content).unwrap();
        let model = CatalogModel {
            id: "fixture".into(),
            name: "Fixture".into(),
            languages: vec![],
            repository: String::new(),
            revision: String::new(),
            filename: "fixture.gguf".into(),
            size_bytes: content.len() as u64,
            sha256: format!("{:x}", Sha256::digest(content)),
            license: String::new(),
            source_url: String::new(),
            base_model: String::new(),
            attribution: String::new(),
            license_url: String::new(),
        };
        assert!(verify_local(&path, &model).is_ok());
        fs::write(&path, b"corrupt model bytes").unwrap();
        assert!(verify_local(&path, &model).is_err());
        fs::write(&path, &content[..4]).unwrap();
        assert!(verify_local(&path, &model).is_err());
    }
    #[test]
    fn capture_downmixes_and_is_bounded() {
        let mut buffer = CaptureBuffer {
            samples: Vec::new(),
            rate: 1,
            channels: 2,
            overflow: false,
            error: None,
            stopping: CancelToken::new(),
        };
        buffer.append(&[0.5_f32, -0.5, 1.0, 0.0]);
        assert_eq!(buffer.samples, vec![0.0, 0.5]);
        buffer.append(&vec![0.1_f32; 300]);
        assert_eq!(buffer.samples.len(), MAX_SECONDS);
        assert!(buffer.overflow);
    }
    #[test]
    fn stop_gate_prevents_post_stop_callback_audio() {
        let stopping = CancelToken::new();
        let mut buffer = CaptureBuffer {
            samples: Vec::with_capacity(RATE),
            rate: RATE as u32,
            channels: 1,
            overflow: false,
            error: None,
            stopping: stopping.clone(),
        };
        buffer.append(&[0.1_f32; 320]);
        stopping.cancel();
        buffer.append(&[0.2_f32; 320]);
        assert_eq!(buffer.samples.len(), 320);
        assert!(!buffer.overflow);
    }
    #[test]
    fn silence_and_tiny_clicks_do_not_transcribe() {
        assert!(!has_speech(&vec![0.0; RATE]));
        assert!(!has_speech(&[1.0; 320]));
        assert!(has_speech(&vec![0.1; RATE]));
    }
    #[test]
    fn resampling_preserves_duration_and_dc() {
        let output = resample(&vec![0.25; 48_000], 48_000);
        assert_eq!(output.len(), RATE);
        assert!(output.iter().all(|s| (*s - 0.25).abs() < 0.0001));
        assert!(resample(&[], 48_000).is_empty());
        assert_eq!(resample(&[0.1, 0.2], 16_000), [0.1, 0.2]);
    }
    #[test]
    fn downsampling_rejects_ultrasonic_aliases() {
        let signal: Vec<f32> = (0..4800)
            .map(|i| (2.0 * std::f32::consts::PI * 12_000.0 * i as f32 / 48_000.0).sin())
            .collect();
        let output = resample(&signal, 48_000);
        let middle = &output[100..output.len() - 100];
        assert!(middle.iter().map(|s| s * s).sum::<f32>() / (middle.len() as f32) < 0.001);
    }
}
