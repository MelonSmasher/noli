//! Where a server keeps app-owned secrets.
//!
//! The store is chosen once at startup and reported in the settings, so a
//! user always knows where their credentials are: there is no silent
//! fallback from one store to another. By default macOS uses the Keychain,
//! Windows the Credential Manager (credentials that stay on this machine and
//! never roam), and Linux an owner-only file in the server dir, because a
//! Linux server is usually started over SSH where no Secret Service session
//! is unlocked. `NOLI_SECRET_STORE=keychain|file` (or `serve --secret-store`)
//! overrides it.

use std::collections::BTreeMap;
use std::path::PathBuf;

use noli_ui_api::{SecretStoreInfo, SecretStoreKind};
use parking_lot::Mutex;

/// The keychain service name; one entry per key.
pub const KEYCHAIN_SERVICE: &str = "codes.noli";

#[derive(Debug, thiserror::Error)]
#[error("{0}")]
pub struct SecretError(pub String);

/// Secrets by key. Blocking: call from `spawn_blocking`.
pub trait SecretStore: Send + Sync + std::fmt::Debug {
    fn get(&self, key: &str) -> Result<Option<String>, SecretError>;
    fn set(&self, key: &str, value: &str) -> Result<(), SecretError>;
    /// Atomically replaces the value only when it still matches `expected`.
    /// `None` as the replacement deletes it; false means another writer won.
    fn compare_exchange(
        &self,
        key: &str,
        expected: Option<&str>,
        replacement: Option<&str>,
    ) -> Result<bool, SecretError>;
    /// Removing a missing key succeeds.
    fn delete(&self, key: &str) -> Result<(), SecretError>;
    /// What `settings` reports.
    fn info(&self) -> SecretStoreInfo;
}

/// Parses `keychain` or `file`.
pub fn parse_kind(text: &str) -> Option<SecretStoreKind> {
    match text {
        "keychain" => Some(SecretStoreKind::Keychain),
        "file" => Some(SecretStoreKind::File),
        _ => None,
    }
}

/// The platform default when nothing was chosen: the OS store on macOS and
/// Windows, the file on Linux.
pub fn default_kind() -> SecretStoreKind {
    if cfg!(any(target_os = "macos", windows)) {
        SecretStoreKind::Keychain
    } else {
        SecretStoreKind::File
    }
}

/// Opens the chosen store. Locked keychains remain unavailable without fallback.
pub fn open(kind: SecretStoreKind, file: PathBuf) -> Result<Box<dyn SecretStore>, SecretError> {
    let store: Box<dyn SecretStore> = match kind {
        SecretStoreKind::Keychain => Box::new(KeychainStore),
        SecretStoreKind::File => Box::new(FileStore::new(file)),
    };
    Ok(store)
}

/// The OS credential store: the macOS Keychain, the Secret Service on
/// Linux, or the Windows Credential Manager.
#[derive(Debug)]
pub struct KeychainStore;

/// All server data directories share the user's keychain service. Hold the same
/// advisory file lock across processes for each complete keychain mutation.
/// The stable lock file is never replaced or removed while servers can use it.
fn keychain_write_lock() -> Result<noli_platform::fs::LockedFile, SecretError> {
    #[cfg(unix)]
    let root = crate::paths::home_dir()
        .filter(|home| !home.as_os_str().is_empty())
        .ok_or_else(|| SecretError("HOME is not set for the keychain lock".into()))?
        .join(".noli");
    // Next to the default server directory, in machine-local AppData.
    #[cfg(windows)]
    let root = crate::paths::noli_root().map_err(|error| SecretError(format!("keychain lock directory: {error}")))?;
    let dir = root.join("keychain-locks");
    crate::paths::create_private_dir(&dir)
        .map_err(|error| SecretError(format!("keychain lock directory: {error}")))?;
    let file = noli_platform::fs::PrivateOpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .open(dir.join(format!("{KEYCHAIN_SERVICE}.lock")))
        .map_err(|error| SecretError(format!("keychain lock file: {error}")))?;
    noli_platform::fs::LockedFile::lock(file).map_err(|error| SecretError(format!("keychain lock: {error}")))
}

/// The keyring crate's native stores (Keychain, Secret Service).
#[cfg(unix)]
mod backend {
    use super::{KEYCHAIN_SERVICE, SecretError};

    fn entry(key: &str) -> Result<keyring::Entry, SecretError> {
        keyring::Entry::new(KEYCHAIN_SERVICE, key).map_err(error)
    }

    fn error(e: keyring::Error) -> SecretError {
        SecretError(format!("keychain: {e}"))
    }

    pub(super) fn get(key: &str) -> Result<Option<String>, SecretError> {
        match entry(key)?.get_password() {
            Ok(value) => Ok(Some(value)),
            Err(keyring::Error::NoEntry) => Ok(None),
            Err(e) => Err(error(e)),
        }
    }

    pub(super) fn set(key: &str, value: &str) -> Result<(), SecretError> {
        entry(key)?.set_password(value).map_err(error)
    }

    pub(super) fn delete(key: &str) -> Result<(), SecretError> {
        match entry(key)?.delete_credential() {
            Ok(()) | Err(keyring::Error::NoEntry) => Ok(()),
            Err(e) => Err(error(e)),
        }
    }

    pub(super) const NAME: &str = if cfg!(target_os = "macos") { "macOS Keychain" } else { "Secret Service" };
}

/// Credential Manager generic credentials named `codes.noli/<key>`, persisted
/// on this machine only (keyring's Windows store would let them roam).
#[cfg(windows)]
mod backend {
    use super::{KEYCHAIN_SERVICE, SecretError};

    fn target(key: &str) -> String {
        format!("{KEYCHAIN_SERVICE}/{key}")
    }

    fn error(e: std::io::Error) -> SecretError {
        SecretError(format!("Credential Manager: {e}"))
    }

    pub(super) fn get(key: &str) -> Result<Option<String>, SecretError> {
        let Some(mut bytes) = noli_platform::credentials::read(&target(key)).map_err(error)? else { return Ok(None) };
        // Moves the buffer out without copying; the caller owns the String.
        String::from_utf8(std::mem::take(&mut *bytes)).map(Some).map_err(|invalid| {
            zeroize::Zeroize::zeroize(&mut invalid.into_bytes());
            SecretError(format!("Credential Manager: {} is not UTF-8", target(key)))
        })
    }

    pub(super) fn set(key: &str, value: &str) -> Result<(), SecretError> {
        noli_platform::credentials::write(&target(key), value.as_bytes()).map_err(error)
    }

    pub(super) fn delete(key: &str) -> Result<(), SecretError> {
        noli_platform::credentials::delete(&target(key)).map_err(error)
    }

    pub(super) const NAME: &str = "Windows Credential Manager";
}

impl SecretStore for KeychainStore {
    fn get(&self, key: &str) -> Result<Option<String>, SecretError> {
        backend::get(key)
    }

    fn set(&self, key: &str, value: &str) -> Result<(), SecretError> {
        let _write = keychain_write_lock()?;
        backend::set(key, value)
    }

    fn delete(&self, key: &str) -> Result<(), SecretError> {
        let _write = keychain_write_lock()?;
        backend::delete(key)
    }

    fn compare_exchange(
        &self,
        key: &str,
        expected: Option<&str>,
        replacement: Option<&str>,
    ) -> Result<bool, SecretError> {
        let _write = keychain_write_lock()?;
        let current = backend::get(key)?.map(zeroize::Zeroizing::new);
        if current.as_ref().map(|value| value.as_str()) != expected {
            return Ok(false);
        }
        if replacement == expected { return Ok(true); }
        match replacement {
            Some(value) => backend::set(key, value)?,
            None => backend::delete(key)?,
        }
        Ok(true)
    }

    fn info(&self) -> SecretStoreInfo {
        SecretStoreInfo {
            kind: SecretStoreKind::Keychain,
            location: format!("{} (service {KEYCHAIN_SERVICE})", backend::NAME),
        }
    }
}

/// A JSON object of secrets in a file only the server's user can read (mode
/// 0600 in a 0700 directory on Unix, an owner-only DACL on Windows),
/// rewritten atomically.
#[derive(Debug)]
pub struct FileStore {
    path: PathBuf,
    write: Mutex<()>,
}

impl FileStore {
    pub fn new(path: PathBuf) -> Self {
        Self {
            path,
            write: Mutex::new(()),
        }
    }

    /// Lock a stable sibling inode, never the atomically replaced secret file.
    /// Separate FileStore instances and server processes share this lock.
    fn write_lock(&self) -> Result<noli_platform::fs::LockedFile, SecretError> {
        let parent = self.path.parent().filter(|path| !path.as_os_str().is_empty())
            .ok_or_else(|| SecretError("Secret file requires a parent directory.".into()))?;
        crate::paths::create_private_dir(parent)
            .map_err(|_| SecretError("Secret store lock directory is unavailable.".into()))?;
        let mut lock_path = self.path.as_os_str().to_os_string();
        lock_path.push(".lock");
        let file = noli_platform::fs::PrivateOpenOptions::new().read(true).write(true).create(true).truncate(false)
            .open(PathBuf::from(lock_path))
            .map_err(|_| SecretError("Secret store lock file is unavailable.".into()))?;
        noli_platform::fs::LockedFile::lock(file).map_err(|_| SecretError("Secret store write lock is unavailable.".into()))
    }

    fn load(&self) -> Result<BTreeMap<String, String>, SecretError> {
        match noli_platform::fs::read(&self.path) {
            Ok(bytes) => {
                let private = noli_platform::fs::is_private(&self.path)
                    .map_err(|e| SecretError(format!("{}: {e}", self.path.display())))?;
                if !private {
                    return Err(SecretError(format!(
                        "{} is readable by other users; make it private to your account ({})",
                        self.path.display(),
                        if cfg!(windows) { "remove every other account from its permissions" } else { "chmod 600" },
                    )));
                }
                serde_json::from_slice(&bytes)
                    .map_err(|e| SecretError(format!("{}: {e}", self.path.display())))
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(BTreeMap::new()),
            Err(e) => Err(SecretError(format!("{}: {e}", self.path.display()))),
        }
    }

    fn save(&self, secrets: &BTreeMap<String, String>) -> Result<(), SecretError> {
        let bytes = serde_json::to_vec(secrets).map_err(|e| SecretError(e.to_string()))?;
        crate::paths::write_atomic(&self.path, &bytes, 0o600)
            .map_err(|e| SecretError(format!("{}: {e}", self.path.display())))
    }
}

impl SecretStore for FileStore {
    fn get(&self, key: &str) -> Result<Option<String>, SecretError> {
        Ok(self.load()?.remove(key))
    }

    fn set(&self, key: &str, value: &str) -> Result<(), SecretError> {
        let _write = self.write.lock();
        let _process_write = self.write_lock()?;
        let mut secrets = self.load()?;
        secrets.insert(key.to_owned(), value.to_owned());
        self.save(&secrets)
    }

    fn compare_exchange(
        &self,
        key: &str,
        expected: Option<&str>,
        replacement: Option<&str>,
    ) -> Result<bool, SecretError> {
        let _write = self.write.lock();
        let _process_write = self.write_lock()?;
        let mut secrets = self.load()?;
        if secrets.get(key).map(String::as_str) != expected {
            return Ok(false);
        }
        if replacement == expected { return Ok(true); }
        match replacement {
            Some(value) => {
                secrets.insert(key.to_owned(), value.to_owned());
            }
            None => {
                secrets.remove(key);
            }
        }
        self.save(&secrets)?;
        Ok(true)
    }

    fn delete(&self, key: &str) -> Result<(), SecretError> {
        let _write = self.write.lock();
        let _process_write = self.write_lock()?;
        let mut secrets = self.load()?;
        if secrets.remove(key).is_some() {
            self.save(&secrets)?;
        }
        Ok(())
    }

    fn info(&self) -> SecretStoreInfo {
        SecretStoreInfo {
            kind: SecretStoreKind::File,
            location: format!("{} ({})", self.path.display(), if cfg!(windows) { "owner-only ACL" } else { "0600" }),
        }
    }
}

#[cfg(test)]
#[allow(clippy::expect_used)]
mod tests {
    use super::*;

    #[test]
    fn file_store_is_private_and_refuses_a_readable_file() {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("secrets.json");
        let store = FileStore::new(path.clone());
        assert_eq!(store.get("k").expect("get"), None);
        store.set("k", "v").expect("set");
        assert!(noli_platform::fs::is_private(&path).expect("private"));
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = std::fs::metadata(&path).expect("meta").permissions().mode();
            assert_eq!(mode & 0o777, 0o600);
        }
        assert_eq!(store.get("k").expect("get").as_deref(), Some("v"));
        store.delete("k").expect("delete");
        store.delete("k").expect("delete twice");
        assert_eq!(store.get("k").expect("get"), None);

        // The Windows ACL negative control is noli_platform's
        // `set_private_restricts_a_shared_file_and_directory`.
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o644)).expect("chmod");
            assert!(
                store.get("k").is_err(),
                "a world-readable file is not trusted"
            );
        }
    }

    #[test]
    fn independent_file_stores_share_cas_and_preserve_unrelated_entries() {
        use std::sync::{Arc, Barrier};
        let directory = tempfile::tempdir().expect("directory");
        let path = directory.path().join("secrets.json");
        let store = FileStore::new(path.clone());
        store.set("rotating", "original").expect("seed");
        store.set("unrelated", "retained").expect("unrelated");
        let barrier = Arc::new(Barrier::new(20));
        let threads: Vec<_> = (0..20).map(|index| {
            let path = path.clone(); let barrier = barrier.clone();
            std::thread::spawn(move || {
                let independent = FileStore::new(path);
                barrier.wait();
                let won = independent.compare_exchange("rotating", Some("original"), Some(&format!("winner-{index}"))).expect("CAS");
                independent.set(&format!("entry-{index}"), "preserved").expect("independent set");
                won
            })
        }).collect();
        let winners = threads.into_iter().map(|thread| usize::from(thread.join().expect("thread"))).sum::<usize>();
        assert_eq!(winners,1);
        assert_eq!(store.get("unrelated").expect("read").as_deref(),Some("retained"));
        for index in 0..20 { assert_eq!(store.get(&format!("entry-{index}")).expect("read").as_deref(),Some("preserved")); }
        assert!(!store.compare_exchange("rotating",Some("original"),None).expect("stale delete"));
        let current = store.get("rotating").expect("current");
        assert!(!store.compare_exchange("rotating", Some("original"), Some("original")).expect("stale publication probe"));
        #[cfg(unix)]
        let inode = { use std::os::unix::fs::MetadataExt; std::fs::metadata(&path).expect("metadata").ino() };
        assert!(store.compare_exchange("rotating", current.as_deref(), current.as_deref()).expect("current publication probe"));
        #[cfg(unix)]
        { use std::os::unix::fs::MetadataExt; assert_eq!(std::fs::metadata(&path).expect("metadata").ino(), inode, "a read-only CAS must not replace the vault"); }
        assert!(store.compare_exchange("rotating",current.as_deref(),None).expect("delete"));
        assert!(store.get("rotating").expect("gone").is_none());
    }

    #[test]
    #[ignore = "subprocess helper for cross_process_file_store_cas"]
    fn file_store_cas_child() {
        let path = std::env::var_os("NOLI_TEST_SECRET_CAS_DIR").expect("isolated directory");
        let directory = PathBuf::from(path);
        let id = std::process::id().to_string();
        std::fs::write(directory.join(format!("ready-{id}")),b"").expect("ready");
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(20);
        while !directory.join("release").exists() {
            assert!(std::time::Instant::now() < deadline,"parent barrier timed out");
            std::thread::sleep(std::time::Duration::from_millis(2));
        }
        let store = FileStore::new(directory.join("secrets.json"));
        let won = store.compare_exchange("rotating",Some("original"),Some(&id)).expect("CAS");
        store.set(&format!("child-{id}"),"preserved").expect("independent write");
        if won { std::fs::write(directory.join(format!("winner-{id}")),b"").expect("winner"); }
    }

    #[test]
    fn cross_process_file_store_cas() {
        let directory = tempfile::tempdir().expect("directory");
        let store = FileStore::new(directory.path().join("secrets.json"));
        store.set("rotating","original").expect("seed");
        store.set("unrelated","retained").expect("seed unrelated");
        let executable = std::env::current_exe().expect("test executable");
        let mut children: Vec<_> = (0..8).map(|_| std::process::Command::new(&executable)
            .args(["--exact","secrets::tests::file_store_cas_child","--ignored"])
            .env("NOLI_TEST_SECRET_CAS_DIR",directory.path())
            .stdout(std::process::Stdio::null()).spawn().expect("child")).collect();
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(20);
        loop {
            let ready = std::fs::read_dir(directory.path()).expect("barrier").filter_map(std::result::Result::ok)
                .filter(|entry| entry.file_name().to_string_lossy().starts_with("ready-")).count();
            if ready == children.len() { break; }
            if std::time::Instant::now() >= deadline {
                for child in &mut children { let _ = child.kill(); let _ = child.wait(); }
                panic!("child barrier timed out");
            }
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
        std::fs::write(directory.path().join("release"),b"").expect("release");
        for child in &mut children {
            assert!(child.wait().expect("child exit").success());
            assert_eq!(store.get(&format!("child-{}",child.id())).expect("child entry").as_deref(),Some("preserved"));
        }
        let winners = std::fs::read_dir(directory.path()).expect("results").filter_map(std::result::Result::ok)
            .filter(|entry| entry.file_name().to_string_lossy().starts_with("winner-")).count();
        assert_eq!(winners,1);
        assert_eq!(store.get("unrelated").expect("unrelated").as_deref(),Some("retained"));
    }
}
