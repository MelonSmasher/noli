//! Shell attachment disk qualification, never server qualification.
//! Fixture bytes pass through the production attachment staging, fsync and
//! atomic rename. The gate models a stalled disk commit; it does not claim
//! that the host kernel or filesystem itself was slow.
#![cfg(feature = "qualification")]

use std::{collections::VecDeque, io::Read, os::unix::fs::PermissionsExt, path::{Path, PathBuf}, sync::Arc, time::{Duration, Instant}};
use parking_lot::{Condvar, Mutex};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};

const MAX_BYTES: u64 = 8 * 1024 * 1024;
const RESULTS: usize = 8;
const MAX_HOLD: Duration = Duration::from_secs(120);

#[derive(Debug)]
struct GateState {
    held: bool,
    reached: bool,
    timed_out: bool,
    thread: Option<String>,
}

#[derive(Debug)]
pub(crate) struct WriteGate {
    state: Mutex<GateState>,
    changed: Condvar,
}

impl WriteGate {
    fn new() -> Arc<Self> {
        Arc::new(Self { state: Mutex::new(GateState { held: true, reached: false, timed_out: false, thread: None }), changed: Condvar::new() })
    }

    pub(crate) fn wait(&self) -> Result<(), &'static str> {
        let deadline = Instant::now() + MAX_HOLD;
        let mut state = self.state.lock();
        state.reached = true;
        state.thread = Some(std::thread::current().name().unwrap_or("unnamed").to_owned());
        // This is the injected stalled disk. Condvar releases its own mutex;
        // no production state or cancellation lock is held here.
        while state.held {
            let remaining = deadline.saturating_duration_since(Instant::now());
            if remaining.is_zero() {
                state.held = false;
                state.timed_out = true;
                return Err("Qualification disk gate exceeded 120 seconds");
            }
            self.changed.wait_for(&mut state, remaining);
        }
        Ok(())
    }

    fn release(&self) {
        self.state.lock().held = false;
        self.changed.notify_all();
    }

    fn snapshot(&self) -> Value {
        let state = self.state.lock();
        json!({"held":state.held,"reached":state.reached,"timedOut":state.timed_out,"workerThread":state.thread,"point":"attachment_before_sync_all"})
    }
}

struct Run {
    id: u64,
    bytes: u64,
    seed: u8,
    started: Instant,
    gate: Arc<WriteGate>,
    download: crate::attachments::QualificationDownload,
}

#[derive(Clone)]
struct Published {
    bytes: u64,
    sha256: String,
}

#[derive(Default)]
struct State {
    active: Option<Arc<Run>>,
    results: VecDeque<Value>,
    published: Option<Published>,
    completed: u64,
}

/// Own this on the qualification socket's dedicated control thread. No method
/// waits for disk workers. There is one active job, no queued jobs, eight retained
/// results, one output file and at most one production staging file.
pub(crate) struct Controller {
    directory: Arc<tempfile::TempDir>,
    state: Arc<Mutex<State>>,
    next_id: u64,
}

impl Controller {
    pub(crate) fn new(root: &Path) -> Result<Self, String> {
        let data = std::env::var_os("NOLI_DATA_DIR").map(PathBuf::from)
            .ok_or("Qualification requires disposable NOLI_DATA_DIR")?;
        Self::new_at(root, &data)
    }

    fn new_at(root: &Path, data: &Path) -> Result<Self, String> {
        let root = root.canonicalize().map_err(|error| error.to_string())?;
        let data = data.canonicalize().map_err(|error| error.to_string())?;
        if root.metadata().map_err(|error| error.to_string())?.permissions().mode() & 0o077 != 0
            || data == root || !data.starts_with(&root)
            || noli_platform::fs::read_to_string(root.join("disposable")).map_err(|error| error.to_string())? != "noli-qualification-v1\n" {
            return Err("Qualification I/O requires owner-only marked scratch root and nested data".into());
        }
        let directory = tempfile::Builder::new().prefix("attachment-io-").tempdir_in(root).map_err(|error| error.to_string())?;
        Ok(Self { directory: Arc::new(directory), state: Arc::new(Mutex::new(State::default())), next_id: 0 })
    }

    pub(crate) fn start(&mut self, bytes: u64, seed: u8) -> Result<Value, String> {
        if !(1..=MAX_BYTES).contains(&bytes) { return Err("Qualification attachment size must be 1 through 8388608 bytes".into()); }
        let mut state = self.state.lock();
        if state.active.is_some() { return Err("One attachment job is already active; cancel/release and await its result first".into()); }
        self.next_id = self.next_id.checked_add(1).ok_or("Qualification job id exhausted")?;
        let gate = WriteGate::new();
        let run = Arc::new(Run { id: self.next_id, bytes, seed, started: Instant::now(), download: crate::attachments::QualificationDownload::new(Arc::clone(&gate)), gate });
        let previous = state.published.clone();
        state.active = Some(Arc::clone(&run));
        drop(state);
        let directory = Arc::clone(&self.directory);
        let shared = Arc::clone(&self.state);
        tauri::async_runtime::spawn(async move {
            let destination = directory.path().join("output.bin");
            let saved = run.download.save(destination, run.bytes, run.seed).await;
            let committed = matches!(&saved, Ok(true));
            let error = saved.err().map(|error| error.message);
            let (bytes, seed) = (run.bytes, run.seed);
            let checked = tauri::async_runtime::spawn_blocking(move || {
                let expected = if committed { Some(Published { bytes, sha256: fixture_digest(bytes, seed) }) } else { previous };
                let verification = verify_file(directory.path(), expected.as_ref());
                (verification, expected)
            }).await;
            let (verification, published) = match checked {
                Ok(value) => value,
                Err(error) => (json!({"integrityOk":false,"error":format!("Verification worker failed: {error}")}), None),
            };
            let result = json!({"id":run.id,"bytes":run.bytes,"seed":run.seed,"saved":committed,"error":error,"elapsedMs":run.started.elapsed().as_secs_f64()*1000.0,"gate":run.gate.snapshot(),"verification":verification});
            let mut state = shared.lock();
            state.active = None;
            state.published = published;
            state.completed += 1;
            if state.results.len() == RESULTS { state.results.pop_front(); }
            state.results.push_back(result);
        });
        Ok(json!({"accepted":true,"id":self.next_id,"bytes":bytes,"seed":seed}))
    }

    pub(crate) fn status(&self) -> Value {
        let state = self.state.lock();
        json!({"evidence":"shell_attachment_disk_commit","active":state.active.as_ref().map(|run|json!({"id":run.id,"bytes":run.bytes,"seed":run.seed,"elapsedMs":run.started.elapsed().as_secs_f64()*1000.0,"gate":run.gate.snapshot()})),"activeWorkers":usize::from(state.active.is_some()),"workerLimit":1,"queuedWorkers":0,"resultLimit":RESULTS,"completed":state.completed,"results":state.results})
    }

    fn active(&self, id: u64) -> Result<Arc<Run>, String> {
        self.state.lock().active.as_ref().filter(|run|run.id == id).cloned().ok_or_else(||"No active attachment job with this id".into())
    }

    pub(crate) fn release(&self, id: u64) -> Result<Value, String> {
        let run = self.active(id)?;
        run.gate.release();
        Ok(json!({"id":id,"released":true}))
    }

    pub(crate) fn cancel(&self, id: u64) -> Result<Value, String> {
        let run = self.active(id)?;
        let cancelled = run.download.cancel();
        // Release after setting the production token, never before it. A gate
        // held before fsync has not acquired the atomic rename phase lock.
        run.gate.release();
        Ok(json!({"id":id,"cancelled":cancelled}))
    }
}

impl Drop for Controller {
    fn drop(&mut self) {
        if let Some(run) = self.state.lock().active.clone() {
            run.download.cancel();
            run.gate.release();
        }
    }
}

pub(crate) fn fixture_chunk(offset: u64, length: usize, seed: u8) -> Vec<u8> {
    (0..length).map(|index| seed.wrapping_add((offset + index as u64) as u8)).collect()
}

fn fixture_digest(bytes: u64, seed: u8) -> String {
    let mut digest = Sha256::new();
    let mut offset = 0;
    let mut buffer = [0_u8; 64 * 1024];
    while offset < bytes {
        let length = (bytes - offset).min(buffer.len() as u64) as usize;
        for (index, byte) in buffer[..length].iter_mut().enumerate() {
            *byte = seed.wrapping_add((offset + index as u64) as u8);
        }
        digest.update(&buffer[..length]);
        offset += length as u64;
    }
    format!("{:x}", digest.finalize())
}

fn verify_file(directory: &Path, expected: Option<&Published>) -> Value {
    let verify = || -> std::io::Result<Value> {
        let output = directory.join("output.bin");
        let mut staging_files = 0;
        for entry in std::fs::read_dir(directory)? {
            if entry?.file_name() != "output.bin" { staging_files += 1; }
        }
        let mut file = match noli_platform::fs::open(output) {
            Ok(file) => file,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(json!({"exists":false,"stagingFiles":staging_files,"integrityOk":expected.is_none() && staging_files == 0})),
            Err(error) => return Err(error),
        };
        let mut digest = Sha256::new();
        let mut bytes = 0_u64;
        let mut buffer = [0_u8; 64 * 1024];
        loop {
            let read = file.read(&mut buffer)?;
            if read == 0 { break; }
            bytes += read as u64;
            digest.update(&buffer[..read]);
        }
        let sha256 = format!("{:x}", digest.finalize());
        let correct = expected.is_some_and(|expected|expected.bytes == bytes && expected.sha256 == sha256);
        Ok(json!({"exists":true,"bytes":bytes,"sha256":sha256,"stagingFiles":staging_files,"integrityOk":correct && staging_files == 0}))
    };
    verify().unwrap_or_else(|error|json!({"integrityOk":false,"error":error.to_string()}))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn controller() -> (tempfile::TempDir, Controller) {
        let root = tempfile::tempdir().unwrap();
        std::fs::set_permissions(root.path(), std::fs::Permissions::from_mode(0o700)).unwrap();
        std::fs::write(root.path().join("disposable"), "noli-qualification-v1\n").unwrap();
        let data = root.path().join("data");
        std::fs::create_dir(&data).unwrap();
        let controller = Controller::new_at(root.path(), &data).unwrap();
        (root, controller)
    }

    async fn await_status(controller: &Controller, predicate: impl Fn(&Value) -> bool) -> Value {
        tokio::time::timeout(Duration::from_secs(5), async {
            loop {
                let status = controller.status();
                if predicate(&status) { return status; }
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
        }).await.unwrap()
    }

    #[test]
    fn refuses_unmarked_shared_or_non_nested_scratch() {
        let root = tempfile::tempdir().unwrap();
        let data = root.path().join("data");
        std::fs::create_dir(&data).unwrap();
        assert!(Controller::new_at(root.path(), &data).is_err());
        std::fs::write(root.path().join("disposable"), "noli-qualification-v1\n").unwrap();
        assert!(Controller::new_at(root.path(), root.path()).is_err());
        let outside = tempfile::tempdir().unwrap();
        assert!(Controller::new_at(root.path(), outside.path()).is_err());
        std::fs::set_permissions(root.path(), std::fs::Permissions::from_mode(0o755)).unwrap();
        assert!(Controller::new_at(root.path(), &data).is_err());
    }

    #[tokio::test(flavor = "current_thread")]
    async fn production_attachment_future_yields_while_disk_worker_is_held() {
        let directory = tempfile::tempdir().unwrap();
        let gate = WriteGate::new();
        let download = crate::attachments::QualificationDownload::new(Arc::clone(&gate));
        let destination = directory.path().join("output.bin");
        let saving = download.save(destination.clone(), 513, 19);
        tokio::pin!(saving);
        let probe = async {
            tokio::time::timeout(Duration::from_secs(5), async {
                while gate.snapshot()["reached"] != true {
                    tokio::time::sleep(Duration::from_millis(5)).await;
                }
            }).await.unwrap();
            for _ in 0..10 {
                tokio::time::sleep(Duration::from_millis(10)).await;
                assert_eq!(gate.snapshot()["held"], true);
                assert!(!destination.exists());
            }
            gate.release();
        };
        // Poll the production save on this single-thread runtime, not a
        // separate Tauri runtime, so inline blocking would starve the probe.
        let (saved, ()) = tokio::join!(saving, probe);
        assert!(saved.unwrap());
        assert_eq!(std::fs::read(destination).unwrap(), (0..513).map(|index|19_u8.wrapping_add(index as u8)).collect::<Vec<_>>());
    }

    #[tokio::test(flavor = "current_thread")]
    async fn held_production_commit_keeps_runtime_free_and_cancel_preserves_final_output() {
        let (_root, mut controller) = controller();
        let first = controller.start(512 * 1024 + 17, 19).unwrap()["id"].as_u64().unwrap();
        await_status(&controller, |value|value["active"]["gate"]["reached"] == true).await;
        assert!(controller.start(32, 1).is_err());
        let mut ticks = 0;
        for _ in 0..10 {
            tokio::time::sleep(Duration::from_millis(10)).await;
            ticks += 1;
            assert_eq!(controller.status()["active"]["gate"]["held"], true);
            assert_eq!(controller.status()["activeWorkers"], 1);
            assert_eq!(controller.status()["completed"], 0);
        }
        assert_eq!(ticks, 10);
        controller.release(first).unwrap();
        let saved = await_status(&controller, |value|value["completed"] == 1).await;
        assert_eq!(saved["results"][0]["saved"], true);
        assert_eq!(saved["results"][0]["verification"]["integrityOk"], true);
        let digest = saved["results"][0]["verification"]["sha256"].clone();
        let second = controller.start(1024 * 1024 + 7, 83).unwrap()["id"].as_u64().unwrap();
        await_status(&controller, |value|value["active"]["gate"]["reached"] == true).await;
        assert!(controller.cancel(first).is_err());
        assert!(controller.release(first).is_err());
        assert_eq!(controller.cancel(second).unwrap()["cancelled"], true);
        let cancelled = await_status(&controller, |value|value["completed"] == 2).await;
        assert_eq!(cancelled["results"][1]["saved"], false);
        assert_eq!(cancelled["results"][1]["verification"]["integrityOk"], true);
        assert_eq!(cancelled["results"][1]["verification"]["sha256"], digest);
        assert_eq!(cancelled["results"][1]["verification"]["stagingFiles"], 0);
        assert_eq!(cancelled["queuedWorkers"], 0);
        assert_eq!(cancelled["activeWorkers"], 0);
        let third = controller.start(1024 * 1024 + 7, 83).unwrap()["id"].as_u64().unwrap();
        await_status(&controller, |value|value["active"]["gate"]["reached"] == true).await;
        assert!(controller.cancel(second).is_err());
        controller.release(third).unwrap();
        let replaced = await_status(&controller, |value|value["completed"] == 3).await;
        assert_eq!(replaced["results"][2]["id"], third);
        assert_eq!(replaced["results"][2]["saved"], true);
        assert_eq!(replaced["results"][2]["verification"]["integrityOk"], true);
        assert_ne!(replaced["results"][2]["verification"]["sha256"], digest);
        assert_eq!(replaced["results"][2]["verification"]["bytes"], 1024 * 1024 + 7);
    }

    #[tokio::test]
    async fn cancellation_without_prior_output_and_results_stay_bounded() {
        let (_root, mut controller) = controller();
        for completed in 1..=RESULTS + 3 {
            let id = controller.start(513, completed as u8).unwrap()["id"].as_u64().unwrap();
            await_status(&controller, |value|value["active"]["gate"]["reached"] == true).await;
            assert_eq!(controller.cancel(id).unwrap()["cancelled"], true);
            let status = await_status(&controller, |value|value["completed"] == completed).await;
            let results = status["results"].as_array().unwrap();
            assert_eq!(results.len(), completed.min(RESULTS));
            let last = results.last().unwrap();
            assert_eq!(last["id"], id);
            assert_eq!(last["verification"]["exists"], false);
            assert_eq!(last["verification"]["integrityOk"], true);
        }
    }
}
