//! Disposable packaged-server gates around real blocking activation work.
//! No wire methods, production defaults or host tracing settings change.
#![cfg(feature = "qualification")]

use std::{fs::File, io::Read, os::unix::fs::{MetadataExt, OpenOptionsExt, PermissionsExt}, path::{Path, PathBuf}, time::{Duration, Instant}};
use fs2::FileExt;
use serde::Deserialize;
use serde_json::json;

const MAX_HOLD: Duration = Duration::from_secs(120);
const POLL: Duration = Duration::from_millis(10);
const LIMIT: u64 = 4096;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Arm { id: u64, point: String }
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Signal { id: u64 }

pub(crate) struct Gate {
    root: PathBuf,
    arm: Arm,
    lock: File,
    started: Instant,
    complete: bool,
}

fn read_control(path: &Path, private: bool) -> Result<Option<Vec<u8>>, String> {
    let file = match noli_platform::fs::open_options().read(true).custom_flags(nix::libc::O_NOFOLLOW | nix::libc::O_NONBLOCK).open(path) {
        Ok(file) => file,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(format!("Cannot open qualification control: {error}")),
    };
    let metadata = file.metadata().map_err(|error|error.to_string())?;
    if !metadata.is_file() || metadata.nlink() != 1 || metadata.uid() != nix::unistd::geteuid().as_raw() || metadata.len() > LIMIT
        || (private && metadata.permissions().mode() & 0o077 != 0) {
        return Err("Qualification controls must be bounded owner-only regular files".into());
    }
    let mut bytes = Vec::with_capacity(metadata.len() as usize);
    file.take(LIMIT + 1).read_to_end(&mut bytes).map_err(|error|error.to_string())?;
    if bytes.len() as u64 > LIMIT { return Err("Qualification control exceeds 4096 bytes".into()); }
    Ok(Some(bytes))
}

fn validate(root: &Path, data: &Path, managed: &Path) -> Result<PathBuf, String> {
    let root = root.canonicalize().map_err(|error|error.to_string())?;
    let data = data.canonicalize().map_err(|error|error.to_string())?;
    let managed = managed.canonicalize().map_err(|error|error.to_string())?;
    let metadata = root.metadata().map_err(|error|error.to_string())?;
    if !metadata.is_dir() || metadata.uid() != nix::unistd::geteuid().as_raw() || metadata.permissions().mode() & 0o077 != 0
        || data == root || !data.starts_with(&root) || managed != data.join("managed-omp")
        || read_control(&root.join("disposable"), false)?.as_deref() != Some(b"noli-qualification-v1\n".as_slice()) {
        return Err("Server qualification requires owned mode0700 marked scratch root and its nested NOLI_DATA_DIR".into());
    }
    Ok(root)
}

impl Gate {
    pub(crate) fn enter(managed: &Path, point: &str) -> Result<Option<Self>, String> {
        let Some(root) = std::env::var_os("NOLI_QUALIFICATION_DIR") else { return Ok(None); };
        let data = std::env::var_os("NOLI_DATA_DIR").ok_or("Server qualification requires NOLI_DATA_DIR")?;
        let root = validate(Path::new(&root), Path::new(&data), managed)?;
        Self::enter_at(root, point)
    }

    fn enter_at(root: PathBuf, point: &str) -> Result<Option<Self>, String> {
        let path = root.join("server-io.arm.json");
        let Some(bytes) = read_control(&path, true)? else { return Ok(None); };
        let arm: Arm = serde_json::from_slice(&bytes).map_err(|_|"Invalid server qualification arm JSON")?;
        if arm.id == 0 || !matches!(arm.point.as_str(), "activation_recovery" | "activation_publish") {
            return Err("Server qualification arm requires positive id and known activation point".into());
        }
        if arm.point != point { return Ok(None); }
        let lock = noli_platform::fs::open_options().read(true).write(true).create(true).truncate(false).mode(0o600)
            .custom_flags(nix::libc::O_NOFOLLOW | nix::libc::O_NONBLOCK).open(root.join("server-io.lock")).map_err(|error|error.to_string())?;
        let metadata = lock.metadata().map_err(|error|error.to_string())?;
        if !metadata.is_file() || metadata.nlink() != 1 || metadata.uid() != nix::unistd::geteuid().as_raw() || metadata.permissions().mode() & 0o077 != 0 {
            return Err("Server qualification lock must be an owner-only regular file".into());
        }
        lock.try_lock_exclusive().map_err(|_|"A server qualification gate is already active; no jobs are queued")?;
        // Claim one arm under the cross-process lock. A replacement arm is
        // never consumed by the older worker that read the previous id.
        let current = read_control(&path, true)?.ok_or("Server qualification arm was withdrawn")?;
        let current: Arm = serde_json::from_slice(&current).map_err(|_|"Invalid server qualification arm JSON")?;
        if current.id != arm.id || current.point != arm.point { return Err("Server qualification arm changed before admission".into()); }
        if let Some(previous) = read_control(&root.join("server-io.status.json"), true)? {
            let previous: serde_json::Value = serde_json::from_slice(&previous).map_err(|_|"Invalid previous server qualification status")?;
            let previous = previous["id"].as_u64().ok_or("Previous server qualification status has no id")?;
            if arm.id <= previous { return Err("Server qualification ids must increase; stale signals cannot be reused".into()); }
        }
        std::fs::remove_file(path).map_err(|error|error.to_string())?;
        let mut gate = Self { root, arm, lock, started: Instant::now(), complete: false };
        gate.status("held", true)?;
        loop {
            // Finite diagnostic hold only. These owner-file probes never run
            // on an async worker and stop entirely when the gate is idle.
            if gate.signal("server-io.cancel.json")? {
                gate.status("cancelled", false)?;
                gate.complete = true;
                return Err("Server qualification activation cancelled before mutation".into());
            }
            if gate.signal("server-io.release.json")? {
                gate.status("released", false)?;
                return Ok(Some(gate));
            }
            if gate.started.elapsed() >= MAX_HOLD {
                gate.status("timed_out", false)?;
                gate.complete = true;
                return Err("Server qualification gate exceeded 120 seconds".into());
            }
            std::thread::sleep(POLL);
        }
    }

    fn signal(&self, filename: &str) -> Result<bool, String> {
        let Some(bytes) = read_control(&self.root.join(filename), true)? else { return Ok(false); };
        let signal: Signal = serde_json::from_slice(&bytes).map_err(|_|"Invalid server qualification signal JSON")?;
        Ok(signal.id == self.arm.id)
    }

    fn status(&self, outcome: &str, held: bool) -> Result<(), String> {
        let bytes = serde_json::to_vec(&json!({"id":self.arm.id,"point":self.arm.point,"outcome":outcome,"held":held,"elapsedMs":self.started.elapsed().as_secs_f64()*1000.0,"workerThread":std::thread::current().name().unwrap_or("unnamed"),"pid":std::process::id(),"workerLimit":1,"queuedWorkers":0,"resultLimit":1,"evidence":"server_activation_blocking_worker"})).map_err(|error|error.to_string())?;
        crate::paths::write_atomic(&self.root.join("server-io.status.json"), &bytes, 0o600).map_err(|error|error.to_string())
    }

    pub(crate) fn complete(mut self) -> Result<(), String> {
        self.status("completed", false)?;
        self.complete = true;
        Ok(())
    }
}

impl Drop for Gate {
    fn drop(&mut self) {
        if !self.complete { let _ = self.status("failed", false); }
        let _ = FileExt::unlock(&self.lock);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    fn root() -> tempfile::TempDir {
        let root = tempfile::tempdir().unwrap();
        std::fs::set_permissions(root.path(), std::fs::Permissions::from_mode(0o700)).unwrap();
        std::fs::write(root.path().join("disposable"), b"noli-qualification-v1\n").unwrap();
        root
    }
    fn control(root: &Path, name: &str, bytes: &[u8]) { crate::paths::write_atomic(&root.join(name), bytes, 0o600).unwrap(); }
    fn status(root: &Path) -> serde_json::Value { serde_json::from_slice(&std::fs::read(root.join("server-io.status.json")).unwrap()).unwrap() }
    fn await_held(root: &Path) {
        let start = Instant::now();
        loop {
            if std::fs::read(root.join("server-io.status.json")).ok().and_then(|bytes|serde_json::from_slice::<serde_json::Value>(&bytes).ok()).is_some_and(|value|value["held"] == true) { break; }
            assert!(start.elapsed() < Duration::from_secs(5));
            std::thread::sleep(POLL);
        }
    }

    #[test]
    fn rejects_unmarked_outside_data_and_shared_controls() {
        let root = root();
        let data = root.path().join("data");
        let managed = data.join("managed-omp");
        std::fs::create_dir_all(&managed).unwrap();
        assert!(validate(root.path(), &data, &managed).is_ok());
        assert!(validate(root.path(), root.path(), &managed).is_err());
        let outside = tempfile::tempdir().unwrap();
        assert!(validate(root.path(), outside.path(), &managed).is_err());
        control(root.path(), "server-io.arm.json", br#"{"id":1,"point":"activation_recovery"}"#);
        std::fs::set_permissions(root.path().join("server-io.arm.json"), std::fs::Permissions::from_mode(0o644)).unwrap();
        assert!(Gate::enter_at(root.path().to_owned(), "activation_recovery").is_err());
        std::fs::remove_file(root.path().join("server-io.arm.json")).unwrap();
        let external = outside.path().join("control");
        std::fs::write(&external, br#"{"id":1,"point":"activation_recovery"}"#).unwrap();
        std::os::unix::fs::symlink(&external, root.path().join("server-io.arm.json")).unwrap();
        assert!(Gate::enter_at(root.path().to_owned(), "activation_recovery").is_err());
        std::fs::remove_file(root.path().join("disposable")).unwrap();
        assert!(validate(root.path(), &data, &managed).is_err());
    }

    #[test]
    fn cancel_prevents_mutation_and_stale_release_does_not_release_next_gate() {
        let root = root();
        control(root.path(), "server-io.arm.json", br#"{"id":1,"point":"activation_recovery"}"#);
        let worker_root = root.path().to_owned();
        let worker = std::thread::spawn(move || {
            let gate = Gate::enter_at(worker_root.clone(), "activation_recovery")?;
            std::fs::write(worker_root.join("output"), b"stale").unwrap();
            gate.unwrap().complete()
        });
        await_held(root.path());
        control(root.path(), "server-io.arm.json", br#"{"id":77,"point":"activation_recovery"}"#);
        assert!(Gate::enter_at(root.path().to_owned(), "activation_recovery").is_err());
        assert_eq!(status(root.path())["id"], 1, "a rejected worker must not replace the active observation");
        control(root.path(), "server-io.cancel.json", br#"{"id":1}"#);
        assert!(worker.join().unwrap().is_err());
        assert!(!root.path().join("output").exists());
        assert_eq!(status(root.path())["outcome"], "cancelled");
        control(root.path(), "server-io.release.json", br#"{"id":1}"#);
        control(root.path(), "server-io.arm.json", br#"{"id":2,"point":"activation_recovery"}"#);
        let worker_root = root.path().to_owned();
        let worker = std::thread::spawn(move || {
            let gate = Gate::enter_at(worker_root.clone(), "activation_recovery").unwrap().unwrap();
            crate::paths::write_atomic(&worker_root.join("output"), b"final", 0o600).unwrap();
            gate.complete().unwrap();
        });
        await_held(root.path());
        std::thread::sleep(Duration::from_millis(30));
        assert_eq!(status(root.path())["held"], true);
        assert!(!root.path().join("output").exists());
        control(root.path(), "server-io.release.json", br#"{"id":2}"#);
        worker.join().unwrap();
        assert_eq!(status(root.path())["id"], 2);
        assert_eq!(status(root.path())["outcome"], "completed");
        assert_eq!(std::fs::read(root.path().join("output")).unwrap(), b"final");
        assert_eq!(status(root.path())["workerLimit"], 1);
        assert_eq!(status(root.path())["resultLimit"], 1);
    }
}
