//! Recovery for native credentials outside an owned scratch directory.
//! Call only after the owner lock and worker-group exit have been established.
use std::{io::{self, Read}, path::{Component, Path}};
use serde::Deserialize;
use sha2::{Digest, Sha256};
use unicode_normalization::UnicodeNormalization;

const MANIFEST: &str = "native-keychain-cleanup.json";
const MARKER: &str = ".noli-keychain-owner.json";
const LIMIT: u64 = 64 * 1024;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Manifest { version: u64, items: Vec<Item> }
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Item { directory: String, service: String, account: String, nonce: String }
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Marker { version: u64, service: String, account: String, nonce: String }
fn invalid() -> io::Error { io::Error::other("native keychain cleanup ownership unavailable") }

fn owned_file(home: &Path, relative: &Path) -> io::Result<std::fs::File> {
    #[cfg(unix)]
    let file = {
        use std::os::unix::fs::OpenOptionsExt;
        use nix::{fcntl::{openat, OFlag}, sys::stat::Mode};
        let mut directory = std::fs::OpenOptions::new().read(true)
            .custom_flags(nix::libc::O_DIRECTORY | nix::libc::O_NOFOLLOW | nix::libc::O_CLOEXEC).open(home)?;
        let mut components = relative.components().peekable();
        loop {
            let Some(Component::Normal(name)) = components.next() else { return Err(invalid()) };
            let flags = OFlag::O_RDONLY | OFlag::O_NOFOLLOW | OFlag::O_CLOEXEC | OFlag::O_NONBLOCK;
            let next = std::fs::File::from(openat(&directory, Path::new(name),
                if components.peek().is_some() { flags | OFlag::O_DIRECTORY } else { flags }, Mode::empty())?);
            if components.peek().is_none() { break next; }
            directory = next;
        }
    };
    #[cfg(windows)]
    let file = noli_platform::fs::open_beneath_without_links(home, relative)?;
    let metadata = file.metadata()?;
    if !metadata.is_file() || !noli_platform::fs::is_private_with_metadata(home.join(relative), &metadata)?
        || noli_platform::fs::link_count(&file, &metadata)? != 1 { return Err(invalid()); }
    Ok(file)
}
fn decode<T: serde::de::DeserializeOwned>(file: std::fs::File) -> io::Result<T> {
    let mut bytes = Vec::new();
    file.take(LIMIT + 1).read_to_end(&mut bytes)?;
    if bytes.len() > LIMIT as usize { return Err(invalid()); }
    serde_json::from_slice(&bytes).map_err(|_| invalid())
}
fn service(home: &Path, relative: &Path) -> io::Result<String> {
    let directory = home.join(relative);
    let normalized: String = directory.to_str().ok_or_else(invalid)?.nfc().collect();
    let digest = Sha256::digest(normalized.as_bytes());
    Ok(format!("Claude Code-credentials-{:02x}{:02x}{:02x}{:02x}", digest[0], digest[1], digest[2], digest[3]))
}
fn cleanup_with(home: &Path, mut delete: impl FnMut(&Item) -> io::Result<()>) -> io::Result<()> {
    let file = match owned_file(home, Path::new(MANIFEST)) {
        Ok(file) => file,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(()),
        Err(error) => return Err(error),
    };
    let manifest: Manifest = decode(file)?;
    if manifest.version != 1 || manifest.items.len() > 64 { return Err(invalid()); }
    // Validate the entire ownership record before any external credential mutation.
    let mut directories = std::collections::BTreeSet::new();
    let mut services = std::collections::BTreeSet::new();
    for item in &manifest.items {
        let Some(id) = item.directory.strip_prefix("native-credentials/") else { return Err(invalid()) };
        if uuid::Uuid::parse_str(id).is_err() || id.contains(['/', '\\']) || uuid::Uuid::parse_str(&item.nonce).is_err()
            || item.account.is_empty() || item.account.len() > 256
            || !item.account.bytes().all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'_' | b'.' | b'-'))
            || !directories.insert(&item.directory) || !services.insert((&item.service, &item.account))
            || service(home, Path::new(&item.directory))? != item.service { return Err(invalid()); }
        let marker: Marker = decode(owned_file(home, &Path::new(&item.directory).join(MARKER))?)?;
        if marker.version != 1 || marker.nonce != item.nonce || marker.service != item.service || marker.account != item.account {
            return Err(invalid());
        }
    }
    for item in &manifest.items { delete(item)?; }
    // The caller removes scratch only after all deletes succeed. A crash or
    // partial failure retains the complete manifest; missing-item deletes retry safely.
    Ok(())
}

pub(super) fn cleanup(home: &Path) -> io::Result<()> {
    cleanup_with(home, |item| {
        #[cfg(target_os = "macos")]
        {
            use std::{process::Stdio, time::Duration};
            tokio::runtime::Handle::current().block_on(async {
                let mut command = tokio::process::Command::new("/usr/bin/security");
                command.args(["delete-generic-password", "-a", &item.account, "-s", &item.service])
                    .env_clear().env("HOME", home).env("USER", &item.account).env("PATH", "/usr/bin:/bin")
                    .stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null()).kill_on_drop(true);
                let mut child = command.spawn()?;
                match tokio::time::timeout(Duration::from_secs(5), child.wait()).await {
                    Ok(Ok(status)) if matches!(status.code(), Some(0 | 44)) => Ok(()),
                    Ok(_) => Err(invalid()),
                    Err(_) => { let _ = child.kill().await; Err(invalid()) }
                }
            })
        }
        #[cfg(not(target_os = "macos"))]
        { let _ = item; Err(invalid()) }
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    fn fixture() -> (tempfile::TempDir, serde_json::Value) {
        let home = tempfile::tempdir().unwrap();
        let directory = format!("native-credentials/{}", uuid::Uuid::new_v4());
        noli_platform::fs::create_private_dir_all(home.path().join(&directory)).unwrap();
        let item = json!({"directory":directory,"service":service(home.path(), Path::new(&directory)).unwrap(),"account":"synthetic","nonce":uuid::Uuid::new_v4().to_string()});
        let marker = json!({"version":1,"service":item["service"],"account":item["account"],"nonce":item["nonce"]});
        private_json(&home.path().join(&directory).join(MARKER), &marker);
        private_json(&home.path().join(MANIFEST), &json!({"version":1,"items":[item.clone()]}));
        (home, item)
    }
    fn private_json(path: &Path, value: &serde_json::Value) {
        let file = noli_platform::fs::PrivateOpenOptions::new().write(true).create(true).truncate(true).open(path).unwrap();
        serde_json::to_writer(file, value).unwrap();
    }
    #[test]
    fn cleanup_failure_preserves_owned_records_for_retry() {
        let (home, item) = fixture();
        assert!(cleanup_with(home.path(), |_| Err(io::Error::other("synthetic unavailable"))).is_err());
        assert!(home.path().join(MANIFEST).is_file());
        assert!(home.path().join(item["directory"].as_str().unwrap()).join(MARKER).is_file());
        let mut deleted = Vec::new();
        cleanup_with(home.path(), |entry| { deleted.push((entry.service.clone(), entry.account.clone())); Ok(()) }).unwrap();
        assert_eq!(deleted, [(item["service"].as_str().unwrap().to_owned(), "synthetic".to_owned())]);
    }
    #[test]
    fn malformed_or_unowned_records_never_mutate_the_keychain() {
        for field in ["directory", "service", "account", "nonce"] {
            let (home, mut item) = fixture();
            item[field] = json!(if field == "directory" { "../foreign" } else { "foreign" });
            private_json(&home.path().join(MANIFEST), &json!({"version":1,"items":[item]}));
            assert!(cleanup_with(home.path(), |_| panic!("unowned deletion")).is_err());
            assert!(home.path().join(MANIFEST).exists());
        }
    }
    #[test]
    #[cfg(unix)]
    fn linked_ownership_records_never_authorize_deletion() {
        let (home, item) = fixture();
        let marker = home.path().join(item["directory"].as_str().unwrap()).join(MARKER);
        std::fs::rename(&marker, home.path().join("foreign")).unwrap();
        std::os::unix::fs::symlink(home.path().join("foreign"), &marker).unwrap();
        assert!(cleanup_with(home.path(), |_| panic!("linked ownership deletion")).is_err());
    }

    #[cfg(target_os = "macos")]
    #[tokio::test]
    async fn macos_recovery_removes_only_owned_credentials_from_private_keychain() {
        async fn security(home: &Path, args: &[&str]) -> i32 {
            let mut command = tokio::process::Command::new("/usr/bin/security");
            command.args(args).env_clear().env("HOME", home).env("USER", "synthetic").env("PATH", "/usr/bin:/bin")
                .stdin(std::process::Stdio::null()).kill_on_drop(true);
            tokio::time::timeout(std::time::Duration::from_secs(5), command.output()).await.unwrap().unwrap()
                .status.code().unwrap_or(-1)
        }
        let (home, item) = fixture();
        let keychain = home.path().join("Library/Keychains/recovery.keychain-db");
        noli_platform::fs::create_private_dir_all(home.path().join("Library/Preferences")).unwrap();
        noli_platform::fs::create_private_dir_all(keychain.parent().unwrap()).unwrap();
        let directory = home.path().to_owned();
        let selected = keychain.clone();
        // Join catches assertion failures so the parent still removes the
        // disposable keychain. Neither branch selects or unlocks a host keychain.
        let result = tokio::spawn(async move {
            let selected = selected.to_str().unwrap();
            assert_eq!(security(&directory, &["create-keychain", "-p", &uuid::Uuid::new_v4().to_string(), selected]).await, 0);
            assert_eq!(security(&directory, &["default-keychain", "-d", "user", "-s", selected]).await, 0);
            assert_eq!(security(&directory, &["list-keychains", "-d", "user", "-s", selected]).await, 0);
            let service = item["service"].as_str().unwrap();
            let foreign = format!("noli-unrelated-{}", uuid::Uuid::new_v4());
            for name in [service, foreign.as_str()] {
                assert_eq!(security(&directory, &["add-generic-password", "-a", "synthetic", "-s", name, "-w", "synthetic-recovery-secret"]).await, 0);
            }
            let target = directory.clone();
            tokio::task::spawn_blocking(move || cleanup(&target)).await.unwrap().unwrap();
            assert_eq!(security(&directory, &["find-generic-password", "-a", "synthetic", "-s", service]).await, 44);
            assert_eq!(security(&directory, &["find-generic-password", "-a", "synthetic", "-s", &foreign]).await, 0);
        }).await;
        if keychain.exists() {
            assert_eq!(security(home.path(), &["delete-keychain", keychain.to_str().unwrap()]).await, 0);
        }
        result.unwrap();
    }
}
