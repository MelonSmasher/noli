use std::{io::{self, Read, Seek, Write}, path::{Path, PathBuf}};
use noli_platform::fs::{LockedFile, PrivateOpenOptions};
#[path = "keychain_cleanup.rs"]
mod keychain_cleanup;

const VERSION: u64 = 1;
const OWNER: &str = "owner.lock";

/// The owner lock covers preparation, process lifetime and final reaping. A
/// recovery pass additionally proves the recorded worker group no longer exists.
pub(super) struct Scratch {
    pub directory: PathBuf,
    owner: Option<LockedFile>,
}

fn private_directory(path: &Path) -> io::Result<()> {
    noli_platform::fs::create_private_dir_all(path)?;
    let metadata = std::fs::symlink_metadata(path)?;
    if !metadata.is_dir() || metadata.file_type().is_symlink() {
        return Err(io::Error::other("private native directory required"));
    }
    noli_platform::fs::set_private(path)
}

fn gate(root: &Path) -> io::Result<LockedFile> {
    private_directory(root)?;
    let path = root.join(".ownership.lock");
    if std::fs::symlink_metadata(&path).is_ok_and(|metadata| !metadata.is_file() || metadata.file_type().is_symlink()) {
        return Err(io::Error::other("private native ownership lock required"));
    }
    let file = PrivateOpenOptions::new().read(true).write(true).create(true).open(path)?;
    if !noli_platform::fs::is_private_with_metadata(root.join(".ownership.lock"), &file.metadata()?)? {
        return Err(io::Error::other("private native ownership lock required"));
    }
    // Cross-process filesystem ownership is the exception: this blocking-only
    // gate prevents a recovery pass racing creation/registration, never dispatch.
    LockedFile::lock(file)
}

#[cfg(unix)]
fn open_owner(root: &Path, name: &std::ffi::OsStr) -> io::Result<std::fs::File> {
    use std::os::unix::fs::OpenOptionsExt;
    use nix::{fcntl::{openat, OFlag}, sys::stat::Mode};
    let root = std::fs::OpenOptions::new().read(true)
        .custom_flags(nix::libc::O_DIRECTORY | nix::libc::O_NOFOLLOW | nix::libc::O_CLOEXEC).open(root)?;
    let directory = openat(&root, Path::new(name), OFlag::O_RDONLY | OFlag::O_DIRECTORY | OFlag::O_NOFOLLOW | OFlag::O_CLOEXEC, Mode::empty())?;
    Ok(std::fs::File::from(openat(&directory, OWNER, OFlag::O_RDONLY | OFlag::O_NOFOLLOW | OFlag::O_NONBLOCK | OFlag::O_CLOEXEC, Mode::empty())?))
}

#[cfg(windows)]
fn open_owner(root: &Path, name: &std::ffi::OsStr) -> io::Result<std::fs::File> {
    noli_platform::fs::open_beneath_without_links(root, &PathBuf::from(name).join(OWNER))
}

pub(super) fn reconcile(root: &Path) -> io::Result<()> {
    let mut abandoned = Vec::new();
    {
        let _gate = gate(root)?;
        for entry in std::fs::read_dir(root)? {
            let entry = entry?;
            if entry.file_name().to_str().is_none_or(|name| uuid::Uuid::parse_str(name).is_err())
                || !entry.file_type()?.is_dir() {
                continue;
            }
            let relative = PathBuf::from(entry.file_name()).join(OWNER);
            let Ok(file) = open_owner(root, &entry.file_name()) else { continue };
            let metadata = file.metadata()?;
            if !metadata.is_file() || !noli_platform::fs::is_private_with_metadata(root.join(&relative), &metadata)?
                || noli_platform::fs::link_count(&file, &metadata)? != 1 {
                continue;
            }
            let Some(owner_lock) = LockedFile::try_lock(file, false)? else { continue };
            let mut bytes = Vec::new();
            Read::take(owner_lock.file(), 4097).read_to_end(&mut bytes)?;
            if bytes.len() > 4096 { continue; }
            let Ok(owner) = serde_json::from_slice::<serde_json::Value>(&bytes) else { continue };
            if owner["version"].as_u64() != Some(VERSION) || owner["kind"].as_str() != Some("noli-native-profile") { continue; }
            let Some(pid) = owner["worker"].as_u64().and_then(|pid| u32::try_from(pid).ok()).filter(|pid| *pid != 0) else {
                // Spawn without registration cannot prove the process is gone.
                continue;
            };
            #[cfg(unix)]
            let alive = i32::try_from(pid).ok().is_none_or(noli_platform::process::group_exists);
            #[cfg(windows)]
            let alive = noli_platform::process::exists(pid);
            if !alive { abandoned.push((owner_lock, entry.path())); }
        }
    }
    // No global creation gate across OS credential cleanup. Each individual
    // ownership lease must survive cleanup to exclude a second recovery owner.
    for (_owner, directory) in abandoned { remove_owned(&directory)?; }
    Ok(())
}

fn remove_owned(directory: &Path) -> io::Result<()> {
    keychain_cleanup::cleanup(&directory.join("home"))?;
    std::fs::remove_dir_all(directory)
}

impl Scratch {
    pub fn prepare(root: &Path, directory: PathBuf) -> io::Result<Self> {
        let _gate = gate(root)?;
        noli_platform::fs::create_private_dir(&directory)?;
        let file = match PrivateOpenOptions::new().read(true).write(true).create_new(true).open(directory.join(OWNER)) {
            Ok(file) => file,
            Err(error) => { let _ = std::fs::remove_dir(&directory); return Err(error); }
        };
        let owner = LockedFile::try_lock(file, false)?.ok_or_else(|| io::Error::other("native owner unavailable"))?;
        let scratch = Self { directory: directory.clone(), owner: Some(owner) };
        scratch.record(None)?;
        for name in ["home", "cwd", "tmp", "home/.config", "home/.cache", "home/.local/share"] {
            private_directory(&directory.join(name))?;
        }
        for (name, bytes) in [
            ("worker.mjs", include_bytes!("worker.mjs").as_slice()),
            ("claude.mjs", include_bytes!("claude.mjs").as_slice()),
            ("codex.mjs", include_bytes!("codex.mjs").as_slice()),
        ] {
            PrivateOpenOptions::new().write(true).create_new(true).open(directory.join(name))?.write_all(bytes)?;
        }
        Ok(scratch)
    }

    pub fn record(&self, worker: Option<u32>) -> io::Result<()> {
        let mut file = self.owner.as_ref().ok_or_else(|| io::Error::other("native owner unavailable"))?.file();
        file.rewind()?;
        file.set_len(0)?;
        serde_json::to_writer(&mut file, &serde_json::json!({"kind":"noli-native-profile","version":VERSION,"worker":worker}))?;
        file.sync_data()
    }

    pub async fn cleanup(mut self) {
        if let Some(owner) = self.owner.take() {
            let directory = self.directory.clone();
            let _ = tokio::task::spawn_blocking(move || {
                let _owner = owner;
                let _ = remove_owned(&directory);
            }).await;
        }
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        if let Some(owner) = self.owner.take() {
            let directory = self.directory.clone();
            // Every caller drops this only before spawning, or after reaping
            // the entire owned group. Never perform filesystem I/O on an async
            // worker, and retain the lock through removal.
            tokio::task::spawn_blocking(move || {
                let _owner = owner;
                let _ = remove_owned(&directory);
            });
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn cleanup_keeps_recovery_state_until_credential_ownership_is_valid() {
        let root = tempfile::tempdir().unwrap();
        let directory = root.path().join(uuid::Uuid::new_v4().to_string());
        let scratch = Scratch::prepare(root.path(), directory.clone()).unwrap();
        let manifest = directory.join("home/native-keychain-cleanup.json");
        PrivateOpenOptions::new().write(true).create_new(true).open(&manifest).unwrap().write_all(b"{}").unwrap();
        scratch.cleanup().await;
        assert!(manifest.is_file(), "failed external cleanup discarded its recovery record");
        assert!(directory.join(OWNER).is_file(), "failed cleanup discarded the ownership lease file");
        // An empty durable manifest represents completed external cleanup.
        std::fs::write(&manifest, br#"{"version":1,"items":[]}"#).unwrap();
        remove_owned(&directory).unwrap();
        assert!(!directory.exists());
    }
}
