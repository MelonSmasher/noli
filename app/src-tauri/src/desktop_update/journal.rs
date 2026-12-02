//! Install-path ownership and durable handoff. A lock serializes processes, not
//! just webviews; the journal continues fencing installers after the old PID exits.
use std::ffi::OsString;
use std::fs::{self, File};
use std::io::{self, Write};
use std::path::{Path, PathBuf};

use noli_platform::fs::{PrivateOpenOptions, create_private_dir, is_owned_by_current_user_with_metadata, is_private_with_metadata};
use serde::{Deserialize, Serialize};

use super::discovery::now_ms;

pub(super) const DOCS_URL: &str = "https://github.com/MelonSmasher/noli/blob/main/docs/desktop-updates.md#recovery";

#[derive(Clone, Copy, Debug, Deserialize, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub(super) enum Phase { Handoff, Confirming, Interrupted, RelaunchFailed, HealthFailed }

impl Phase {
    pub fn is_recovery(self) -> bool {
        matches!(self, Self::Interrupted | Self::RelaunchFailed | Self::HealthFailed)
    }
}

#[derive(Clone, Debug, Deserialize, Serialize)]
pub(super) struct Attempt {
    pub id: uuid::Uuid,
    pub offer_id: String,
    pub from_version: String,
    pub to_version: String,
    pub install_path: PathBuf,
    pub backup_path: PathBuf,
    pub phase: Phase,
    pub message: Option<String>,
    pub started_ms: i64,
    pub updated_ms: i64,
    pub pid: u32,
}

#[derive(Clone, Debug)]
pub(super) struct Journal { install_path: PathBuf, path: PathBuf }

pub(super) struct Locked { journal: Journal, _lock: File }

impl Journal {
    /// The input is the canonical outer AppImage path, never a profile path.
    pub fn new(install_path: &Path) -> Option<Self> {
        let mut name = OsString::from(".");
        name.push(install_path.file_name()?);
        name.push(".noli-update");
        Some(Self { install_path: install_path.to_owned(), path: install_path.with_file_name(name) })
    }

    fn check_dir(&self) -> io::Result<()> {
        let metadata = fs::symlink_metadata(&self.path)?;
        if !metadata.is_dir() || !is_owned_by_current_user_with_metadata(&self.path, &metadata)? || !is_private_with_metadata(&self.path, &metadata)? {
            return Err(io::Error::new(io::ErrorKind::PermissionDenied, "Desktop update journal must be a private directory owned by the current user"));
        }
        Ok(())
    }

    /// Only an admitted installer can create the journal and its lock.
    pub fn lock(&self) -> io::Result<Locked> {
        let created = match create_private_dir(&self.path) {
            Ok(()) => true,
            Err(error) if error.kind() == io::ErrorKind::AlreadyExists => false,
            Err(error) => return Err(error),
        };
        // A folder without Unix permissions (exFAT, NTFS, CIFS) can't hold
        // private update files. Leave nothing behind that fences later launches.
        if created && let Err(error) = self.check_dir() {
            let _ = fs::remove_dir(&self.path);
            return Err(if error.kind() == io::ErrorKind::PermissionDenied {
                io::Error::new(io::ErrorKind::PermissionDenied, "This AppImage's folder can't hold private update files, for example on a drive without Unix permissions. Move Noli to a folder in your home directory, or download the update from the release page.")
            } else { error });
        }
        self.open_lock(true)
    }

    pub fn lock_existing(&self) -> io::Result<Locked> { self.open_lock(false) }

    fn open_lock(&self, create: bool) -> io::Result<Locked> {
        self.check_dir()?;
        let path = self.path.join("install.lock");
        let file = PrivateOpenOptions::new().read(true).write(true).create(create).open(&path)?;
        file.try_lock().map_err(io::Error::from)?;
        // Cleanup can unlink the lock while another process has it open but
        // hasn't taken the flock yet. Never treat that detached inode as owner.
        #[cfg(unix)]
        {
            use std::os::unix::fs::MetadataExt;
            let opened = file.metadata()?;
            let named = fs::symlink_metadata(&path)?;
            if !named.is_file() || (opened.dev(), opened.ino()) != (named.dev(), named.ino()) {
                return Err(io::Error::new(io::ErrorKind::WouldBlock, "Desktop update lock changed"));
            }
        }
        Ok(Locked { journal: self.clone(), _lock: file })
    }

    pub fn read(&self) -> io::Result<Option<Attempt>> {
        match self.check_dir() {
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
            // A folder that can't be private never recorded an attempt.
            Err(error) if error.kind() == io::ErrorKind::PermissionDenied
                && fs::symlink_metadata(self.path.join("attempt.json")).is_err() => return Ok(None),
            result => result?,
        }
        match noli_platform::fs::read_to_string(self.path.join("attempt.json")) {
            Ok(json) => {
                let attempt: Attempt = serde_json::from_str(&json).map_err(io::Error::other)?;
                if attempt.backup_path != self.backup_path(attempt.id)
                    || attempt.install_path != self.install_path {
                    return Err(io::Error::new(io::ErrorKind::InvalidData, "Invalid desktop update recovery paths"));
                }
                Ok(Some(attempt))
            }
            Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(None),
            Err(error) => Err(error),
        }
    }

    fn backup_path(&self, id: uuid::Uuid) -> PathBuf {
        self.path.join(id.to_string()).join("previous.AppImage")
    }

    pub fn clean_staging(&self) -> io::Result<()> {
        // Staging and sweeping use the same install lock. A concurrent
        // installer may still be downloading or verifying its staged payload.
        let lock = match self.lock_existing() {
            Ok(lock) => lock,
            Err(error) if matches!(error.kind(), io::ErrorKind::NotFound | io::ErrorKind::WouldBlock) => return Ok(()),
            Err(error) => return Err(error),
        };
        for entry in fs::read_dir(&self.path)? {
            let entry = entry?;
            if entry.file_type()?.is_dir() && entry.file_name().as_encoded_bytes().starts_with(b"staging-") {
                fs::remove_dir_all(entry.path())?;
            }
        }
        lock.prune_empty();
        Ok(())
    }
}

impl Locked {
    pub fn stage(self) -> io::Result<Stage> {
        let mut builder = tempfile::Builder::new();
        builder.prefix("staging-");
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            builder.permissions(fs::Permissions::from_mode(0o700));
        }
        let dir = builder.tempdir_in(&self.journal.path)?;
        let path = dir.path().join("payload");
        PrivateOpenOptions::new().write(true).create_new(true).open(&path)?;
        Ok(Stage { owned: Some((dir, self)), path })
    }
}

pub(super) fn sync_dir(path: &Path) -> io::Result<()> {
    #[cfg(unix)]
    File::open(path)?.sync_all()?;
    #[cfg(not(unix))]
    let _ = path;
    Ok(())
}

impl Locked {
    pub fn read(&self) -> io::Result<Option<Attempt>> { self.journal.read() }

    pub fn start(&self, id: uuid::Uuid, offer_id: String, from_version: String, to_version: String) -> io::Result<Attempt> {
        let install_path = self.journal.install_path.clone();
        let started_ms = now_ms();
        let backup_path = self.journal.backup_path(id);
        let dir = backup_path.parent().ok_or_else(|| io::Error::other("Missing update backup directory"))?;
        create_private_dir(dir)?;
        if fs::hard_link(&install_path, &backup_path).is_err() {
            let mut source = noli_platform::fs::open(&install_path)?;
            let mut backup = PrivateOpenOptions::new().write(true).create_new(true).executable(true).open(&backup_path)?;
            io::copy(&mut source, &mut backup)?;
            backup.sync_all()?;
        }
        sync_dir(dir)?;
        sync_dir(&self.journal.path)?;
        if let Some(parent) = self.journal.path.parent() { sync_dir(parent)?; }
        let attempt = Attempt { id, offer_id, from_version, to_version, install_path, backup_path, phase: Phase::Handoff,
            message: None, started_ms, updated_ms: started_ms, pid: std::process::id() };
        self.write(&attempt)?;
        Ok(attempt)
    }

    pub fn write(&self, attempt: &Attempt) -> io::Result<()> {
        let mut temp = tempfile::NamedTempFile::new_in(&self.journal.path)?;
        serde_json::to_writer(&mut temp, attempt).map_err(io::Error::other)?;
        temp.flush()?;
        temp.as_file().sync_all()?;
        temp.persist(self.journal.path.join("attempt.json")).map_err(|err| err.error)?;
        sync_dir(&self.journal.path)
    }

    pub fn complete(&self, attempt: &Attempt, remove_backup: bool) -> io::Result<()> {
        if remove_backup {
            let parent = attempt.backup_path.parent().ok_or_else(|| io::Error::other("Missing backup directory"))?;
            if let Err(error) = fs::remove_dir_all(parent) && error.kind() != io::ErrorKind::NotFound { return Err(error); }
        }
        fs::remove_file(self.journal.path.join("attempt.json"))?;
        sync_dir(&self.journal.path)?;
        self.prune_empty();
        Ok(())
    }

    fn prune_empty(&self) {
        // Only unlink under the held lock and only when nothing will remain.
        // If a new installer creates its lock between unlink and rmdir, rmdir
        // leaves that nonempty directory alone; we do no further journal work.
        let path = &self.journal.path;
        if let Ok(entries) = fs::read_dir(path)
            && entries.into_iter().all(|entry| entry.is_ok_and(|entry| entry.file_name() == "install.lock"))
            && fs::remove_file(path.join("install.lock")).is_ok()
            && fs::remove_dir(path).is_ok()
            && let Some(parent) = path.parent()
            && let Err(error) = sync_dir(parent)
        {
            tracing::debug!(%error, "Could not sync desktop update journal removal");
        }
    }
}

pub(super) struct Stage {
    owned: Option<(tempfile::TempDir, Locked)>,
    pub path: PathBuf,
}

impl Stage {
    pub fn close(mut self) -> io::Result<Locked> {
        let (directory, lock) = self.owned.take().ok_or_else(|| io::Error::other("Missing desktop update staging directory"))?;
        directory.close()?;
        Ok(lock)
    }
}

impl Drop for Stage {
    fn drop(&mut self) {
        if let Some((directory, lock)) = self.owned.take() {
            drop(tauri::async_runtime::spawn_blocking(move || {
                drop(directory);
                lock.prune_empty();
            }));
        }
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;

    #[test]
    fn installer_ownership_and_unresolved_attempt_survive_a_new_coordinator() {
        let data = tempfile::tempdir().unwrap();
        let install = data.path().join("Noli.AppImage");
        fs::write(&install, b"old").unwrap();
        let first = Journal::new(&install).unwrap();
        let second = Journal::new(&install).unwrap();
        assert_eq!(first.path, data.path().join(".Noli.AppImage.noli-update"));
        let guard = first.lock().unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            assert_eq!(fs::metadata(&first.path).unwrap().permissions().mode() & 0o777, 0o700);
        }
        assert_eq!(second.lock().err().unwrap().kind(), io::ErrorKind::WouldBlock);
        // Exercise the lock with an independently opened file in another
        // process, not only with two descriptors owned by this process.
        let child = std::process::Command::new(std::env::current_exe().unwrap())
            .args(["--exact", "desktop_update::journal::tests::lock_contender"])
            .env("NOLI_TEST_UPDATE_INSTALL_PATH", &install)
            .env("XDG_DATA_HOME", data.path().join("other-profile"))
            .env("NOLI_DATA_DIR", data.path().join("other-server-data"))
            .output().unwrap();
        assert!(child.status.success() && String::from_utf8_lossy(&child.stdout).contains("1 passed"), "{child:?}");
        let mut attempt = guard.start(uuid::Uuid::now_v7(), "offer".into(), "1.0.0".into(), "1.1.0".into()).unwrap();
        drop(guard);
        let guard = second.lock().unwrap();
        assert_eq!(guard.read().unwrap().unwrap().id, attempt.id);
        attempt.phase = Phase::HealthFailed;
        guard.write(&attempt).unwrap();
        guard.complete(&attempt, false).unwrap();
        assert!(first.read().unwrap().is_none());
        assert_eq!(fs::read(attempt.backup_path).unwrap(), b"old");
    }

    #[test]
    fn startup_sweep_leaves_live_staging_alone_and_removes_stale_payloads() {
        let data = tempfile::tempdir().unwrap();
        let journal = Journal::new(&data.path().join("Noli.AppImage")).unwrap();
        let staged = journal.lock().unwrap().stage().unwrap();
        let stale = journal.path.join("staging-abandoned");
        fs::create_dir(&stale).unwrap();
        journal.clean_staging().unwrap();
        assert!(staged.path.is_file());
        assert!(stale.is_dir());
        drop(staged.close().unwrap());
        // A process another test spawns holds copies of every open descriptor,
        // this flock included, until its exec. The sweep skips while locked, so
        // retry briefly instead of failing on that window.
        for _ in 0..200 {
            journal.clean_staging().unwrap();
            if !stale.exists() { break; }
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        assert!(!stale.exists());
        #[cfg(unix)]
        assert!(!journal.path.exists());
    }

    #[cfg(unix)]
    #[test]
    fn a_journal_folder_that_cannot_be_private_never_fences_later_launches() {
        use std::os::unix::fs::PermissionsExt;
        let data = tempfile::tempdir().unwrap();
        let journal = Journal::new(&data.path().join("Noli.AppImage")).unwrap();
        // What an exFAT or NTFS mount reports after a 0700 mkdir.
        fs::create_dir(&journal.path).unwrap();
        fs::set_permissions(&journal.path, fs::Permissions::from_mode(0o755)).unwrap();
        assert!(journal.read().unwrap().is_none(), "an empty leftover is not an unresolved attempt");
        assert_eq!(journal.lock().err().unwrap().kind(), io::ErrorKind::PermissionDenied);
        fs::write(journal.path.join("attempt.json"), b"{}").unwrap();
        assert!(journal.read().is_err(), "a recorded attempt is never ignored");
    }

    #[test]
    fn lock_contender() {
        let Some(install) = std::env::var_os("NOLI_TEST_UPDATE_INSTALL_PATH").map(PathBuf::from) else { return; };
        assert_eq!(Journal::new(&install).unwrap().lock().err().unwrap().kind(), io::ErrorKind::WouldBlock);
    }
}
