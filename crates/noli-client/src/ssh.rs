//! External OpenSSH compatibility over the app-owned mesh helper. No private
//! key leaves the helper, and no TCP/hostname transport is configured here.

use std::fs::{File, Permissions, TryLockError};
use std::io::{self, Read, Write};
use std::os::unix::fs::{MetadataExt, PermissionsExt};
use std::path::{Component, Path};
use std::time::{Duration, Instant};

use base64::Engine;
use nix::fcntl::{OFlag, openat, renameat};
use nix::sys::stat::{Mode, mkdirat};
use nix::unistd::{Uid, UnlinkatFlags, unlinkat};
use noli_ui_api::{ErrorClass, Retry, UiError};

/// A stable, pinned alias understood by the host user's OpenSSH client.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SshTarget {
    pub host: String,
}

const MAX_CONFIG: u64 = 1 << 20;
const MARKER: &str = "# Noli managed SSH compatibility (paired mesh only)\n";

fn invalid(message: &'static str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidInput, message)
}

pub(crate) fn ui_error(error: impl std::fmt::Display) -> UiError {
    UiError {
        class: ErrorClass::Storage,
        code: "ssh.configuration".into(),
        message: format!("Cannot prepare secure editor SSH: {error}"),
        correlation_id: uuid::Uuid::now_v7().to_string(),
        retry: Retry::Never,
    }
}

pub(crate) async fn require_openssh() -> io::Result<()> {
    let mut command = if crate::flatpak::active() {
        let mut command = crate::flatpak::host_command();
        command.arg("/usr/bin/ssh");
        tokio::process::Command::from(command)
    } else {
        tokio::process::Command::new("/usr/bin/ssh")
    };
    command
        .arg("-V")
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .kill_on_drop(true);
    match tokio::time::timeout(Duration::from_secs(5), command.status()).await {
        Ok(Ok(status)) if status.success() => Ok(()),
        _ => Err(io::Error::new(
            io::ErrorKind::NotFound,
            "Install the host OpenSSH client at /usr/bin/ssh before opening a remote editor or terminal.",
        )),
    }
}

pub(crate) fn prepare(
    instance: &str,
    host_key: &str,
    executable: &Path,
    control: &Path,
) -> io::Result<SshTarget> {
    let home = std::env::var_os("HOME").ok_or_else(|| invalid("HOME is not set."))?;
    let executable = if crate::flatpak::active() {
        crate::flatpak::host_path(executable)?
    } else {
        executable.to_path_buf()
    };
    prepare_at(Path::new(&home), instance, host_key, &executable, control)
}

fn canonical_instance(instance: &str) -> io::Result<()> {
    if instance.len() != 64
        || !instance
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
    {
        return Err(invalid("Invalid paired instance identity."));
    }
    Ok(())
}

fn canonical_host_key(key: &str) -> io::Result<()> {
    let encoded = key
        .strip_prefix("ssh-ed25519 ")
        .ok_or_else(|| invalid("Expected an Ed25519 SSH host key."))?;
    if encoded.len() != 68 {
        return Err(invalid("Invalid SSH public host key."));
    }
    let bytes = base64::engine::general_purpose::STANDARD
        .decode(encoded)
        .map_err(|_| invalid("Invalid SSH public host key."))?;
    // SSH string("ssh-ed25519") followed by exactly one 32-byte public key.
    if bytes.len() != 51
        || &bytes[..19] != b"\0\0\0\x0bssh-ed25519\0\0\0\x20"
        || base64::engine::general_purpose::STANDARD.encode(&bytes) != encoded
    {
        return Err(invalid("Invalid SSH public host key."));
    }
    Ok(())
}

fn path_text(path: &Path) -> io::Result<&str> {
    let text = path
        .to_str()
        .ok_or_else(|| invalid("SSH paths must be UTF-8."))?;
    if !path.is_absolute()
        || text.chars().any(char::is_control)
        || path
            .components()
            .any(|c| matches!(c, Component::ParentDir | Component::CurDir))
    {
        return Err(invalid(
            "SSH paths must be absolute and contain no control characters or traversal.",
        ));
    }
    Ok(text)
}

// OpenSSH expands percent tokens before invoking the user's shell. A literal
// percent must therefore be doubled even inside a shell-quoted argument.
fn proxy_argument(path: &Path) -> io::Result<String> {
    Ok(format!(
        "'{}'",
        path_text(path)?.replace('%', "%%").replace('\'', "'\\''")
    ))
}

fn config_path(path: &Path) -> io::Result<String> {
    let text = path_text(path)?;
    // Include additionally performs glob, tilde and environment expansion.
    // Refuse ambiguous filenames rather than trust shell escaping here.
    if text.contains(['%', '$', '~', '*', '?', '[', ']', '{', '}', '"', '\\']) {
        return Err(invalid(
            "SSH configuration paths contain unsafe expansion characters.",
        ));
    }
    Ok(format!("\"{text}\""))
}

struct Directory(File);

impl Directory {
    fn home(path: &Path) -> io::Result<Self> {
        path_text(path)?;
        if std::fs::symlink_metadata(path)?.file_type().is_symlink() {
            return Err(invalid("SSH home cannot be a symlink."));
        }
        // Canonicalize OS ancestors (e.g. macOS /var -> /private/var), then
        // traverse by descriptors. Never follow symlinks in managed entries.
        let path = std::fs::canonicalize(path)?;
        let mut directory = Self(File::open("/")?);
        for component in path.components() {
            if let Component::Normal(name) = component {
                directory = Self(File::from(openat(
                    &directory.0,
                    name,
                    OFlag::O_RDONLY | OFlag::O_DIRECTORY | OFlag::O_NOFOLLOW | OFlag::O_CLOEXEC,
                    Mode::empty(),
                )?));
            }
        }
        let metadata = directory.0.metadata()?;
        if metadata.uid() != Uid::effective().as_raw() || metadata.mode() & 0o022 != 0 {
            return Err(invalid(
                "SSH home must be user-owned and not writable by other users.",
            ));
        }
        Ok(directory)
    }

    fn private_child(&self, name: &str) -> io::Result<Self> {
        match mkdirat(&self.0, name, Mode::from_bits_truncate(0o700)) {
            Ok(()) | Err(nix::errno::Errno::EEXIST) => {}
            Err(e) => return Err(e.into()),
        }
        let directory = Self(File::from(openat(
            &self.0,
            name,
            OFlag::O_RDONLY | OFlag::O_DIRECTORY | OFlag::O_NOFOLLOW | OFlag::O_CLOEXEC,
            Mode::empty(),
        )?));
        let metadata = directory.0.metadata()?;
        if metadata.uid() != Uid::effective().as_raw() || metadata.mode() & 0o022 != 0 {
            return Err(invalid("SSH directories must be private and user-owned."));
        }
        directory.0.set_permissions(Permissions::from_mode(0o700))?;
        Ok(directory)
    }

    fn open(&self, name: &str, flags: OFlag) -> io::Result<File> {
        let file = File::from(openat(
            &self.0,
            name,
            flags | OFlag::O_NOFOLLOW | OFlag::O_CLOEXEC | OFlag::O_NONBLOCK,
            Mode::from_bits_truncate(0o600),
        )?);
        let metadata = file.metadata()?;
        if !metadata.is_file()
            || metadata.uid() != Uid::effective().as_raw()
            || metadata.nlink() != 1
            || metadata.mode() & 0o022 != 0
        {
            return Err(invalid(
                "SSH files must be regular, unlinked, user-owned files.",
            ));
        }
        file.set_permissions(Permissions::from_mode(0o600))?;
        Ok(file)
    }

    fn open_lock(&self) -> io::Result<File> {
        // On macOS, concurrent non-exclusive O_CREAT opens of a missing name
        // can return ENOENT even though another caller created the file. Elect
        // one creator, then open its inode without O_CREAT. Never replace it.
        match self.open("lock", OFlag::O_RDWR | OFlag::O_CREAT | OFlag::O_EXCL) {
            Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {
                self.open("lock", OFlag::O_RDWR)
            }
            result => result,
        }
    }

    fn read(&self, name: &str) -> io::Result<Option<Vec<u8>>> {
        let file = match self.open(name, OFlag::O_RDONLY) {
            Ok(file) => file,
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(None),
            Err(e) => return Err(e),
        };
        let mut bytes = Vec::new();
        file.take(MAX_CONFIG + 1).read_to_end(&mut bytes)?;
        if bytes.len() as u64 > MAX_CONFIG {
            return Err(invalid("SSH configuration is too large."));
        }
        Ok(Some(bytes))
    }

    fn replace(&self, name: &str, bytes: &[u8]) -> io::Result<()> {
        // Validate an existing destination, including rejecting symlinks.
        self.read(name)?;
        let temporary = format!(".noli-{}.tmp", uuid::Uuid::new_v4());
        let result = (|| {
            let mut file =
                self.open(&temporary, OFlag::O_WRONLY | OFlag::O_CREAT | OFlag::O_EXCL)?;
            file.write_all(bytes)?;
            file.sync_all()?;
            renameat(&self.0, temporary.as_str(), &self.0, name)?;
            self.0.sync_all()
        })();
        if result.is_err() {
            let _ = unlinkat(&self.0, temporary.as_str(), UnlinkatFlags::NoRemoveDir);
        }
        result
    }
}

fn prepare_at(
    home: &Path,
    instance: &str,
    host_key: &str,
    executable: &Path,
    control: &Path,
) -> io::Result<SshTarget> {
    canonical_instance(instance)?;
    canonical_host_key(host_key)?;
    let binary = proxy_argument(executable)?;
    let socket = proxy_argument(control)?;
    let managed_path = home.join(".ssh/noli");
    config_path(&managed_path)?;
    let include_pattern = format!("{}/*.conf", managed_path.display());
    let host = format!("noli-{instance}");
    let known_name = format!("{host}.known_hosts");
    let known_path = config_path(&managed_path.join(&known_name))?;
    let stage = |name: &'static str| {
        move |error: io::Error| io::Error::new(error.kind(), format!("{name}: {error}"))
    };
    let home = Directory::home(home).map_err(stage("open SSH home"))?;
    let ssh = home
        .private_child(".ssh")
        .map_err(stage("open SSH directory"))?;
    let managed = ssh
        .private_child("noli")
        .map_err(stage("open managed SSH directory"))?;
    let lock = managed
        .open_lock()
        .map_err(stage("open SSH configuration lock"))?;
    // mkdirat handles concurrent bootstrap via EEXIST, and every caller opens
    // the same non-replaced lock inode. Independent file handles contend even
    // within this process; unrelated homes must not share a global I/O gate.
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        match lock.try_lock() {
            Ok(()) => break,
            Err(TryLockError::WouldBlock) if Instant::now() < deadline => {
                std::thread::sleep(Duration::from_millis(20))
            }
            Err(TryLockError::WouldBlock) => {
                return Err(io::Error::new(
                    io::ErrorKind::TimedOut,
                    "SSH configuration is busy.",
                ));
            }
            Err(TryLockError::Error(e)) => return Err(e),
        }
    }
    let known = format!("{host} {host_key}\n");
    if let Some(existing) = managed.read(&known_name)? {
        if existing != known.as_bytes() {
            return Err(invalid(
                "The paired SSH host key changed. Pair the new identity explicitly; existing aliases are never repinned.",
            ));
        }
    } else {
        if managed.read(&format!("{host}.conf"))?.is_some() {
            return Err(invalid(
                "The existing SSH alias lost its pinned host key; refusing to repin.",
            ));
        }
        managed
            .replace(&known_name, known.as_bytes())
            .map_err(stage("write SSH host pin"))?;
    }
    let config = format!(
        "Host {host}\n    HostName {host}\n    User noli\n    Port 22\n    ProxyCommand {binary} ssh-proxy --control {socket} --instance {instance}\n    ProxyJump none\n    HostKeyAlias {host}\n    HostKeyAlgorithms ssh-ed25519\n    StrictHostKeyChecking yes\n    UserKnownHostsFile {known_path}\n    GlobalKnownHostsFile /dev/null\n    KnownHostsCommand none\n    VerifyHostKeyDNS no\n    CheckHostIP no\n    UpdateHostKeys no\n    CanonicalizeHostname no\n    BatchMode yes\n    PreferredAuthentications none\n    PubkeyAuthentication no\n    PasswordAuthentication no\n    KbdInteractiveAuthentication no\n    GSSAPIAuthentication no\n    HostbasedAuthentication no\n    IdentityAgent none\n    IdentityFile none\n    IdentitiesOnly yes\n    ForwardAgent no\n    ForwardX11 no\n    PermitLocalCommand no\n    LocalCommand none\n    RemoteCommand none\n    ControlMaster no\n    ControlPath none\n    ControlPersist no\n    RequestTTY no\n    ConnectTimeout 30\n"
    );
    managed
        .replace(&format!("{host}.conf"), config.as_bytes())
        .map_err(stage("write SSH alias configuration"))?;
    // Start before user defaults (OpenSSH uses first-set wins), restrict the
    // include to Noli aliases, then restore the original top-level context.
    // No original byte, comment, newline or Host/Match block is rewritten.
    let prefix = format!("{MARKER}Host noli-*\n    Include \"{include_pattern}\"\nHost *\n");
    let existing = ssh.read("config")?.unwrap_or_default();
    if !existing.starts_with(prefix.as_bytes()) {
        if existing
            .windows(MARKER.len())
            .any(|part| part == MARKER.as_bytes())
        {
            return Err(invalid(
                "The managed SSH Include was moved or changed; refusing to alter user configuration.",
            ));
        }
        let mut updated = prefix.into_bytes();
        updated.extend_from_slice(&existing);
        ssh.replace("config", &updated)?;
    }
    Ok(SshTarget { host })
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use super::*;
    use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt, symlink};
    use std::path::PathBuf;
    use std::process::Command;

    fn host_key(byte: u8) -> String {
        let mut bytes = b"\0\0\0\x0bssh-ed25519\0\0\0\x20".to_vec();
        bytes.extend_from_slice(&[byte; 32]);
        format!(
            "ssh-ed25519 {}",
            base64::engine::general_purpose::STANDARD.encode(bytes)
        )
    }

    fn home() -> (tempfile::TempDir, PathBuf) {
        let directory = tempfile::tempdir().unwrap();
        let home = directory.path().join("home with spaces and 'quote");
        std::fs::DirBuilder::new()
            .mode(0o700)
            .create(&home)
            .unwrap();
        (directory, home)
    }

    fn prepare(home: &Path, instance: &str, key: &str) -> io::Result<SshTarget> {
        prepare_at(
            home,
            instance,
            key,
            Path::new("/Applications/Noli's app/noli-server%binary"),
            Path::new("/private/runtime 'quote/mesh%control.sock"),
        )
    }

    fn evaluated(home: &Path, host: &str) -> String {
        let output = Command::new("/usr/bin/ssh")
            .args(["-G", "-F"])
            .arg(home.join(".ssh/config"))
            .arg(host)
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        String::from_utf8(output.stdout).unwrap()
    }

    #[test]
    fn preserves_bytes_and_context_and_enforces_effective_openssh_pinning() {
        let (_directory, home) = home();
        std::fs::DirBuilder::new()
            .mode(0o755)
            .create(home.join(".ssh"))
            .unwrap();
        let original = b"# existing config\r\nUser original\nHost ordinary\n  Port 2202\nMatch host special\n  User special-user\nHost *\n  StrictHostKeyChecking no\n  ProxyJump unsafe\n  RemoteCommand wrong\n  ForwardAgent yes\n  RequestTTY force\n# no trailing newline";
        File::options()
            .write(true)
            .create_new(true)
            .mode(0o644)
            .open(home.join(".ssh/config"))
            .unwrap()
            .write_all(original)
            .unwrap();
        let instance = "a".repeat(64);
        let target = prepare(&home, &instance, &host_key(1)).unwrap();
        let first = std::fs::read(home.join(".ssh/config")).unwrap();
        assert!(first.ends_with(original));
        prepare(&home, &instance, &host_key(1)).unwrap();
        prepare(&home, &"b".repeat(64), &host_key(2)).unwrap();
        assert_eq!(std::fs::read(home.join(".ssh/config")).unwrap(), first);
        let config = evaluated(&home, &target.host);
        for line in [
            "user noli",
            "port 22",
            "stricthostkeychecking true",
            "forwardagent no",
            "requesttty false",
            "pubkeyauthentication false",
            "passwordauthentication no",
            "identityagent none",
            "hostkeyalgorithms ssh-ed25519",
            "globalknownhostsfile /dev/null",
        ] {
            // `ssh -G` prints booleans as OpenSSH spells them: macOS 12's 8.6
            // writes `pubkeyauthentication no` where newer releases write
            // `false`. Both mean public-key authentication is off.
            let accepted = [line.to_owned(), line.replace("authentication false", "authentication no")];
            assert!(
                config.lines().any(|actual| accepted.iter().any(|line| actual == line)),
                "missing {line}: {config}"
            );
        }
        assert!(config.contains("proxycommand '"));
        assert!(!config.contains("proxyjump unsafe"));
        let ordinary = evaluated(&home, "ordinary");
        assert!(ordinary.contains("user original\n"));
        assert!(ordinary.contains("port 2202\n"));
        assert!(ordinary.contains("proxyjump unsafe\n"));
        // OpenSSH versions either omit unset RemoteCommand or print `none`.
        // The behavioral boundary is that user defaults cannot replace our command.
        assert!(ordinary.contains("remotecommand wrong\n"));
        assert!(!config.contains("remotecommand wrong\n"));
        assert!(evaluated(&home, "special").contains("user original\n"));
        let known =
            std::fs::read_to_string(home.join(format!(".ssh/noli/{}.known_hosts", target.host)))
                .unwrap();
        assert_eq!(known, format!("{} {}\n", target.host, host_key(1)));
        for name in [".ssh", ".ssh/noli"] {
            assert_eq!(
                std::fs::metadata(home.join(name)).unwrap().mode() & 0o777,
                0o700
            );
        }
        for entry in std::fs::read_dir(home.join(".ssh/noli")).unwrap() {
            assert_eq!(entry.unwrap().metadata().unwrap().mode() & 0o777, 0o600);
        }
        assert_eq!(
            std::fs::metadata(home.join(".ssh/config")).unwrap().mode() & 0o777,
            0o600
        );
    }

    #[test]
    fn existing_pin_cannot_change_or_disappear_under_same_alias() {
        let (_directory, home) = home();
        let instance = "a".repeat(64);
        let target = prepare(&home, &instance, &host_key(1)).unwrap();
        let path = home.join(format!(".ssh/noli/{}.known_hosts", target.host));
        let before = std::fs::read(&path).unwrap();
        assert!(prepare(&home, &instance, &host_key(2)).is_err());
        assert_eq!(std::fs::read(&path).unwrap(), before);
        std::fs::remove_file(path).unwrap();
        assert!(prepare(&home, &instance, &host_key(2)).is_err());
        assert!(prepare(&home, &"b".repeat(64), &host_key(2)).is_ok());
    }

    #[test]
    fn validates_identity_key_and_unsafe_config_paths_before_writing() {
        let (_directory, home) = home();
        for instance in [
            "",
            "short",
            &"A".repeat(64),
            &format!("{}\n", "a".repeat(63)),
            "../escape",
        ] {
            assert!(prepare(&home, instance, &host_key(1)).is_err());
        }
        for key in [
            "",
            "ssh-rsa AAAA",
            &format!("{} comment", host_key(1)),
            &format!("{}\n", host_key(1)),
            "ssh-ed25519 AAAA",
        ] {
            assert!(prepare(&home, &"a".repeat(64), key).is_err());
        }
        assert!(!home.join(".ssh").exists());
        for suffix in [
            "newline\n",
            "percent%",
            "dollar$",
            "glob*",
            "quote\"",
            "back\\slash",
        ] {
            assert!(prepare(&home.join(suffix), &"a".repeat(64), &host_key(1)).is_err());
        }
        for path in ["relative", "/path\nnext", "/a/../b"] {
            assert!(proxy_argument(Path::new(path)).is_err());
        }
    }

    #[test]
    fn proxy_shell_quoting_preserves_spaces_quotes_and_percent() {
        let path = Path::new("/path with 'single' and \"double\" and %h/$HOME/`no`/file");
        let argument = proxy_argument(path).unwrap().replace("%%", "%");
        let output = Command::new("/bin/sh")
            .args(["-c", &format!("printf '%s' {argument}")])
            .output()
            .unwrap();
        assert!(output.status.success());
        assert_eq!(output.stdout, path.as_os_str().as_encoded_bytes());
    }

    #[test]
    fn rejects_symlinks_and_hardlinks_without_modifying_targets() {
        for name in [
            ".ssh",
            ".ssh/noli",
            ".ssh/config",
            ".ssh/noli/lock",
            ".ssh/noli/noli-aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa.conf",
            ".ssh/noli/noli-aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa.known_hosts",
        ] {
            let (directory, home) = home();
            let target = directory.path().join("untouched");
            std::fs::write(&target, b"unchanged").unwrap();
            let link = home.join(name);
            std::fs::DirBuilder::new()
                .recursive(true)
                .mode(0o755)
                .create(link.parent().unwrap())
                .unwrap();
            symlink(&target, link).unwrap();
            assert!(
                prepare(&home, &"a".repeat(64), &host_key(1)).is_err(),
                "{name}"
            );
            assert_eq!(std::fs::read(&target).unwrap(), b"unchanged");
        }
        let (directory, home) = home();
        std::fs::DirBuilder::new()
            .mode(0o755)
            .create(home.join(".ssh"))
            .unwrap();
        let target = directory.path().join("untouched");
        File::options()
            .write(true)
            .create_new(true)
            .mode(0o644)
            .open(&target)
            .unwrap()
            .write_all(b"unchanged")
            .unwrap();
        std::fs::hard_link(&target, home.join(".ssh/config")).unwrap();
        assert!(prepare(&home, &"a".repeat(64), &host_key(1)).is_err());
        assert_eq!(std::fs::read(&target).unwrap(), b"unchanged");
    }

    #[test]
    fn locked_home_does_not_block_another_home() {
        let (_first_dir, first) = home();
        let (_second_dir, second) = home();
        prepare(&first, &"a".repeat(64), &host_key(1)).unwrap();
        let lock = File::options().read(true).write(true).open(first.join(".ssh/noli/lock")).unwrap();
        lock.lock().unwrap();
        let (started, entering) = std::sync::mpsc::channel();
        let (done, completed) = std::sync::mpsc::channel();
        std::thread::scope(|scope| {
            let blocked = scope.spawn(|| {
                started.send(()).unwrap();
                prepare(&first, &"b".repeat(64), &host_key(2))
            });
            entering.recv().unwrap();
            // Give the blocked caller time to reach its on-disk lock wait.
            std::thread::sleep(Duration::from_millis(250));
            scope.spawn(|| { done.send(prepare(&second, &"c".repeat(64), &host_key(3))).unwrap(); });
            let independent = completed.recv_timeout(Duration::from_secs(2));
            lock.unlock().unwrap();
            blocked.join().unwrap().unwrap();
            assert!(independent.unwrap().is_ok(), "another home must not share the lock wait");
        });
    }

    #[test]
    fn concurrent_lock_bootstrap_keeps_one_inode() {
        let (_directory, home) = home();
        let ssh = Directory::home(&home).unwrap().private_child(".ssh").unwrap();
        for round in 0..32 {
            // Keep the parent alive and create it before the race. Only the
            // first creation of the shared lock file is concurrent.
            let managed = ssh.private_child(&format!("bootstrap-{round}")).unwrap();
            let start = std::sync::Barrier::new(4);
            let locks = std::thread::scope(|scope| {
                let workers: Vec<_> = (0..4)
                    .map(|_| {
                        scope.spawn(|| {
                            start.wait();
                            managed.open_lock()
                        })
                    })
                    .collect();
                workers
                    .into_iter()
                    .map(|worker| worker.join().unwrap().unwrap())
                    .collect::<Vec<_>>()
            });
            let metadata = locks[0].metadata().unwrap();
            for lock in &locks {
                let actual = lock.metadata().unwrap();
                assert_eq!((actual.dev(), actual.ino()), (metadata.dev(), metadata.ino()));
                assert_eq!(actual.nlink(), 1);
                assert_eq!(actual.mode() & 0o777, 0o600);
            }
            locks[0].try_lock().unwrap();
            for lock in &locks[1..] {
                assert!(matches!(lock.try_lock(), Err(TryLockError::WouldBlock)));
            }
            let reopened = managed.open_lock().unwrap();
            assert_eq!(reopened.metadata().unwrap().ino(), metadata.ino());
            assert!(matches!(reopened.try_lock(), Err(TryLockError::WouldBlock)));
        }
    }

    #[test]
    fn concurrent_mutations_keep_both_aliases_and_single_include() {
        let (_directory, home) = home();
        std::thread::scope(|scope| {
            for digit in ['a', 'b', 'c', 'd'] {
                let home = &home;
                scope.spawn(move || {
                    prepare(home, &digit.to_string().repeat(64), &host_key(digit as u8)).unwrap()
                });
            }
        });
        let config = std::fs::read_to_string(home.join(".ssh/config")).unwrap();
        assert_eq!(config.matches(MARKER).count(), 1);
        for digit in ['a', 'b', 'c', 'd'] {
            assert!(
                evaluated(&home, &format!("noli-{}", digit.to_string().repeat(64)))
                    .contains("user noli\n")
            );
        }
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod proxy_command_tests {
    use super::*;
    use std::os::unix::fs::DirBuilderExt;
    use std::process::Command;

    #[test]
    fn openssh_preserves_proxy_arguments_through_both_expansion_layers() {
        let directory = tempfile::tempdir().unwrap();
        let home = directory.path().join("home with 'quote");
        std::fs::DirBuilder::new()
            .mode(0o700)
            .create(&home)
            .unwrap();
        let binary = directory.path().join("proxy 'single' \"double\" %h");
        // The fixture records argv only; it never pretends to authenticate SSH.
        std::fs::write(
            &binary,
            b"#!/bin/sh\nprintf '%s\\000' \"$@\" > \"$NOLI_PROXY_ARGV\"\nexit 17\n",
        )
        .unwrap();
        std::fs::set_permissions(&binary, Permissions::from_mode(0o700)).unwrap();
        let capture = directory.path().join("argv");
        let control = directory.path().join("socket 'single' \"double\" %h");
        let mut bytes = b"\0\0\0\x0bssh-ed25519\0\0\0\x20".to_vec();
        bytes.extend_from_slice(&[1; 32]);
        let key = format!(
            "ssh-ed25519 {}",
            base64::engine::general_purpose::STANDARD.encode(bytes)
        );
        let instance = "a".repeat(64);
        let target = prepare_at(&home, &instance, &key, &binary, &control).unwrap();
        let output = Command::new("/usr/bin/ssh")
            .args(["-F"])
            .arg(home.join(".ssh/config"))
            .arg(&target.host)
            .arg("true")
            .env("NOLI_PROXY_ARGV", &capture)
            .output()
            .unwrap();
        assert!(!output.status.success());
        let actual = std::fs::read(capture).unwrap();
        let expected = format!(
            "ssh-proxy\0--control\0{}\0--instance\0{instance}\0",
            control.display()
        );
        assert_eq!(actual, expected.as_bytes());
    }
}
