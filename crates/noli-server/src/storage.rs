//! Retention of Noli-owned browser captures and numbered log rotations.
//! Never scan OMP's global state, temporary directory, attachments or profiles.

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, UNIX_EPOCH};
use noli_platform::fs::LinkInfo;

use crate::runtime::{Failure, Result, Runtime};

fn private_directory(path: &Path) -> Result<()> {
    match std::fs::symlink_metadata(path) {
        Ok(meta) if meta.is_dir() && !meta.file_type().is_symlink() => Ok(()),
        Ok(_) => Err(Failure::conflict("storage.path", "Storage directory is not a regular directory.")),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            match noli_platform::fs::create_private_dir(path) {
                Ok(()) => Ok(()),
                Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => {
                    let meta = std::fs::symlink_metadata(path).map_err(Failure::workspace_io)?;
                    if meta.is_dir() && !meta.file_type().is_symlink() { Ok(()) }
                    else { Err(Failure::conflict("storage.path", "Storage directory was replaced during creation.")) }
                }
                Err(error) => Err(Failure::workspace_io(error)),
            }
        }
        Err(error) => Err(Failure::workspace_io(error)),
    }
}

fn rotated_log(name: &str) -> bool {
    let Some((stem, suffix)) = name.rsplit_once('.') else { return false };
    !suffix.is_empty() && suffix.bytes().all(|byte| byte.is_ascii_digit())
        && (stem.ends_with(".log") || stem.ends_with(".ndjson"))
}

fn prune_files(root: &Path, days: u32, now: i64, logs: bool, still_enabled: &impl Fn() -> bool) -> Result<()> {
    if !(1..=3650).contains(&days) { return Ok(()); }
    let meta = match std::fs::symlink_metadata(root) {
        Ok(meta) => meta,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(()),
        Err(error) => return Err(Failure::workspace_io(error)),
    };
    if !meta.is_dir() || meta.file_type().is_symlink() || crate::workspace::canonical_path(root).map_err(Failure::workspace_io)? != root {
        return Err(Failure::conflict("storage.path", "Storage path has changed identity; cleanup skipped."));
    }
    let cutoff = now.saturating_sub(i64::from(days) * 86_400_000);
    if cutoff <= 0 { return Ok(()); }
    fn visit(directory: &Path, cutoff: i64, logs: bool, still_enabled: &impl Fn() -> bool) -> Result<()> {
        for entry in std::fs::read_dir(directory).map_err(Failure::workspace_io)? {
            let entry = entry.map_err(Failure::workspace_io)?;
            let path = entry.path();
            let meta = std::fs::symlink_metadata(&path).map_err(Failure::workspace_io)?;
            if meta.file_type().is_symlink() { continue; }
            if meta.is_dir() && logs {
                if crate::workspace::canonical_path(&path).map_err(Failure::workspace_io)? == path {
                    visit(&path, cutoff, logs, still_enabled)?;
                }
                continue;
            }
            if !meta.is_file() || (logs && !entry.file_name().to_str().is_some_and(rotated_log)) { continue; }
            let identity = LinkInfo::with_metadata(&path, &meta).map_err(Failure::workspace_io)?;
            if identity.links != 1 { continue; }
            let modified = meta.modified().map_err(Failure::workspace_io)?;
            if modified >= UNIX_EPOCH + Duration::from_millis(cutoff as u64) { continue; }
            if !still_enabled() { return Ok(()); }
            // Do not unlink a replacement, a symlink or a file written during inspection.
            let latest = std::fs::symlink_metadata(&path).map_err(Failure::workspace_io)?;
            if !latest.is_file() || latest.file_type().is_symlink()
                || LinkInfo::with_metadata(&path, &latest).map_err(Failure::workspace_io)? != identity
                || latest.modified().map_err(Failure::workspace_io)? != modified { continue; }
            std::fs::remove_file(&path).map_err(Failure::workspace_io)?;
        }
        Ok(())
    }
    visit(root, cutoff, logs, still_enabled)
}

impl Runtime {
    pub(crate) fn set_storage_logs_dir(&self, path: PathBuf) {
        *self.storage_logs_dir.lock() = Some(path);
    }

    /// An explicit final OMP overlay makes capture ownership deterministic.
    /// Old screenshots in the OS temp directory are deliberately not adopted.
    pub(crate) fn browser_capture_overlay(&self) -> Result<PathBuf> {
        let data = crate::workspace::canonical_path(&self.data_dir).map_err(Failure::workspace_io)?;
        let captures = data.join("browser-artifacts");
        private_directory(&captures)?;
        let path = data.join("storage-browser.json");
        let content = serde_json::to_vec(&serde_json::json!({"browser": {"screenshotDir": captures}}))
            .map_err(|error| Failure::internal("storage.config", error.to_string()))?;
        match std::fs::symlink_metadata(&path) {
            Ok(meta) if !meta.is_file() || meta.file_type().is_symlink() || LinkInfo::with_metadata(&path, &meta).map_err(Failure::workspace_io)?.links != 1 => {
                return Err(Failure::conflict("storage.config", "Browser storage overlay has an unsafe file identity."));
            }
            Ok(_) => {
                if noli_platform::fs::read(&path).map_err(Failure::workspace_io)? == content { return Ok(path); }
            }
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            Err(error) => return Err(Failure::workspace_io(error)),
        }
        // Publish a complete overlay: startup probes and thread launches may
        // request it concurrently, while OMP is opening the previous version.
        let temporary = data.join(format!(".storage-browser-{}.json", uuid::Uuid::new_v4()));
        let publish = (|| {
            use std::io::Write;
            let mut file = noli_platform::fs::PrivateOpenOptions::new().write(true).create_new(true)
                .open(&temporary).map_err(Failure::workspace_io)?;
            file.write_all(&content).map_err(Failure::workspace_io)?;
            std::fs::rename(&temporary, &path).map_err(Failure::workspace_io)
        })();
        if publish.is_err() { let _ = std::fs::remove_file(&temporary); }
        publish?;
        Ok(path)
    }

    pub(crate) async fn cleanup_storage_files(self: &Arc<Self>, now: i64) -> Result<()> {
        let runtime = self.clone();
        tokio::task::spawn_blocking(move || {
            let policy = runtime.core().settings()?.0.storage_cleanup;
            let data = crate::workspace::canonical_path(&runtime.data_dir).map_err(Failure::workspace_io)?;
            if let Some(days) = policy.browser_artifacts_after_days
                && let Err(error) = prune_files(&data.join("browser-artifacts"), days, now, false, &|| {
                    runtime.core().settings().is_ok_and(|(settings, _)| settings.storage_cleanup.browser_artifacts_after_days == Some(days))
                }) {
                tracing::warn!(error = %error, "browser artifact cleanup skipped");
            }
            if let Some(days) = policy.logs_after_days {
                let logs = runtime.storage_logs_dir.lock().clone().unwrap_or_else(|| data.join("logs"));
                if let Err(error) = prune_files(&logs, days, now, true, &|| {
                    runtime.core().settings().is_ok_and(|(settings, _)| settings.storage_cleanup.logs_after_days == Some(days))
                }) {
                    tracing::warn!(error = %error, "rotated log cleanup skipped");
                }
            }
            Ok(())
        }).await.map_err(|error| Failure::internal("storage.task", error.to_string()))?
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;
    fn old_file(path: &Path) {
        std::fs::write(path, "saved bytes").unwrap();
        std::fs::File::options().write(true).open(path).unwrap()
            .set_times(std::fs::FileTimes::new().set_modified(UNIX_EPOCH + Duration::from_secs(100))).unwrap();
    }

    // Unix only: symbolic links need a privilege on Windows.
    #[cfg(unix)]
    #[test]
    fn storage_retention_keeps_current_logs_and_symlink_targets() {
        let dir = tempfile::tempdir().unwrap();
        let root = std::fs::canonicalize(dir.path()).unwrap();
        let logs = root.join("logs");
        std::fs::create_dir(&logs).unwrap();
        old_file(&logs.join("server.log"));
        old_file(&logs.join("server.log.1"));
        old_file(&logs.join("events.ndjson.12"));
        old_file(&logs.join("notes.txt"));
        let nested = logs.join("nested");
        std::fs::create_dir(&nested).unwrap();
        old_file(&nested.join("agent.log.2"));
        old_file(&root.join("outside.log.1"));
        std::os::unix::fs::symlink(root.join("outside.log.1"), logs.join("linked.log.1")).unwrap();
        old_file(&logs.join("hard.log.1"));
        std::fs::hard_link(logs.join("hard.log.1"), root.join("hard-copy")).unwrap();
        std::fs::write(logs.join("fresh.log.1"), "current rotation").unwrap();
        std::fs::File::options().write(true).open(logs.join("fresh.log.1")).unwrap()
            .set_times(std::fs::FileTimes::new().set_modified(UNIX_EPOCH + Duration::from_millis(1_800_000_000_000))).unwrap();
        prune_files(&logs, 8, 1_800_000_000_000, true, &|| true).unwrap();
        for path in ["server.log.1", "events.ndjson.12", "nested/agent.log.2"] { assert!(!logs.join(path).exists(), "{path}"); }
        for path in ["server.log", "notes.txt", "linked.log.1", "hard.log.1", "fresh.log.1"] { assert!(logs.join(path).exists(), "{path}"); }
        assert_eq!(std::fs::read_to_string(root.join("outside.log.1")).unwrap(), "saved bytes");
        std::os::unix::fs::symlink(&logs, root.join("alias")).unwrap();
        assert!(prune_files(&root.join("alias"), 8, 1_800_000_000_000, true, &|| true).is_err());
    }

    #[test]
    fn storage_retention_captures_only_and_policy_recheck() {
        let dir = tempfile::tempdir().unwrap();
        let root = crate::workspace::canonical_path(dir.path()).unwrap();
        let captures = root.join("browser-artifacts");
        std::fs::create_dir(&captures).unwrap();
        old_file(&captures.join("screenshot.png"));
        std::fs::create_dir(captures.join("profile")).unwrap();
        old_file(&captures.join("profile/cookies"));
        old_file(&root.join("attachment.png"));
        prune_files(&captures, 8, 1_800_000_000_000, false, &|| false).unwrap();
        assert!(captures.join("screenshot.png").exists());
        prune_files(&captures, 8, 1_800_000_000_000, false, &|| true).unwrap();
        assert!(!captures.join("screenshot.png").exists());
        assert!(captures.join("profile/cookies").exists());
        assert!(root.join("attachment.png").exists());
    }
}
