//! Where a server keeps its files.
//!
//! `NOLI_SERVER_DIR` (default `~/.noli/server`, or `%LOCALAPPDATA%\Noli\server`
//! on Windows) holds the socket, the lock and pid files, the server id, logs
//! and the secrets file. `NOLI_DATA_DIR` (default: the server dir) holds the
//! database and worktrees, so a test run can point both at scratch folders.
//! Directories are created private to this user (mode 0700, or an
//! owner-only DACL on Windows). Windows keeps this machine-local state out
//! of the roaming `%APPDATA%`: it holds sockets, locks and machine-bound
//! secrets.

use std::path::{Path, PathBuf};

/// Every path the server uses.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ServerPaths {
    pub dir: PathBuf,
    pub data: PathBuf,
}

impl ServerPaths {
    /// From `NOLI_SERVER_DIR` / `NOLI_DATA_DIR`, or the defaults under
    /// [`noli_root`]. A leading `~/` is expanded.
    pub fn from_env() -> std::io::Result<Self> {
        let home = || {
            home_dir().ok_or_else(|| std::io::Error::other("HOME is not set"))
        };
        let expand = |value: std::ffi::OsString| -> std::io::Result<PathBuf> {
            let path = PathBuf::from(value);
            match path.strip_prefix("~") {
                Ok(rest) => Ok(home()?.join(rest)),
                Err(_) => Ok(path),
            }
        };
        let dir = match std::env::var_os("NOLI_SERVER_DIR").filter(|v| !v.is_empty()) {
            Some(dir) => expand(dir)?,
            None => noli_root()?.join("server"),
        };
        let data = match std::env::var_os("NOLI_DATA_DIR").filter(|v| !v.is_empty()) {
            Some(data) => expand(data)?,
            None => dir.clone(),
        };
        Ok(Self::new(absolute(dir)?, absolute(data)?))
    }

    pub fn new(dir: PathBuf, data: PathBuf) -> Self {
        Self { dir, data }
    }

    pub fn socket(&self) -> PathBuf {
        self.dir.join("server.sock")
    }
    pub fn lock(&self) -> PathBuf {
        self.dir.join("server.lock")
    }
    pub fn pidfile(&self) -> PathBuf {
        self.dir.join("server.pid")
    }
    /// Present only while a server is starting; see `instance::StartupBeacon`.
    pub fn startup_beacon(&self) -> PathBuf {
        self.dir.join("server.starting")
    }
    /// Held by the one server allowed to write `server.starting`; see
    /// `instance::InstanceLock::acquire_for_startup`.
    pub fn startup_gate(&self) -> PathBuf {
        self.dir.join("server.starting.lock")
    }
    /// Why an app-owned server exited with an error; see `instance::record_exit_reason`.
    pub fn exit_reason(&self) -> PathBuf {
        self.dir.join("server.error")
    }
    pub fn server_id(&self) -> PathBuf {
        self.dir.join("server-id")
    }
    pub fn secrets(&self) -> PathBuf {
        self.dir.join("secrets.json")
    }
    pub fn logs(&self) -> PathBuf {
        self.dir.join("logs")
    }
    pub fn log_file(&self) -> PathBuf {
        self.logs().join("server.log")
    }
    pub fn database(&self) -> PathBuf {
        self.data.join("noli.db")
    }

    /// Creates the server and data directories (0700).
    pub fn create(&self) -> std::io::Result<()> {
        for dir in [&self.dir, &self.data, &self.logs()] {
            create_private_dir(dir)?;
        }
        Ok(())
    }
}

fn absolute(path: PathBuf) -> std::io::Result<PathBuf> {
    if path.is_absolute() {
        Ok(path)
    } else {
        Ok(std::env::current_dir()?.join(path))
    }
}

/// `$HOME` on Unix; the profile folder (`%USERPROFILE%`) on Windows.
pub(crate) fn home_dir() -> Option<PathBuf> {
    #[cfg(unix)]
    {
        std::env::var_os("HOME").map(PathBuf::from)
    }
    #[cfg(windows)]
    {
        std::env::home_dir()
    }
}

/// `home`, then `rest` (what follows `~` and its separator) as the shell
/// spells `$HOME/rest`: always under `home`. `Path::join` would let a
/// further separator (`~//repo`) or a drive (`~\C:\x`) replace it.
pub(crate) fn under_home(home: &Path, rest: &str) -> PathBuf {
    if rest.is_empty() {
        return home.to_owned();
    }
    let mut path = home.as_os_str().to_owned();
    path.push(std::path::MAIN_SEPARATOR_STR);
    path.push(rest);
    PathBuf::from(path)
}

/// Where Noli keeps per-user state by default: `~/.noli` on Unix, and the
/// machine-local `%LOCALAPPDATA%\Noli` on Windows (the profile's
/// `AppData\Local` when the variable is unset).
pub(crate) fn noli_root() -> std::io::Result<PathBuf> {
    let home = || home_dir().ok_or_else(|| std::io::Error::other("HOME is not set"));
    #[cfg(unix)]
    {
        Ok(home()?.join(".noli"))
    }
    #[cfg(windows)]
    {
        match std::env::var_os("LOCALAPPDATA").filter(|value| !value.is_empty()).map(PathBuf::from) {
            Some(local) if local.is_absolute() => Ok(local.join("Noli")),
            _ => Ok(home()?.join("AppData").join("Local").join("Noli")),
        }
    }
}

/// Creates `dir` and its parents; `dir` itself ends up private even if it
/// already existed with looser permissions. On Windows a `dir` that is
/// already private, down to the grants new entries inherit, is left alone:
/// rewriting a directory's DACL reapplies its inheritable grant to
/// everything below it, which walks the whole tree and changes every
/// descendant's change time, so native configuration in it would look
/// edited outside Noli.
pub fn create_private_dir(dir: &Path) -> std::io::Result<()> {
    noli_platform::fs::create_private_dir_all(dir)?;
    #[cfg(windows)]
    if noli_platform::fs::is_private_dir(dir)? { return Ok(()); }
    noli_platform::fs::set_private(dir)
}

/// This server's stable id, created on first start. Journal positions belong
/// to it, so it must survive restarts; it lives in the server dir, next to
/// the data it names.
pub fn server_id(paths: &ServerPaths) -> std::io::Result<String> {
    let path = paths.server_id();
    match noli_platform::fs::read_to_string(&path) {
        Ok(text) => {
            let id = text.trim();
            if uuid::Uuid::parse_str(id).is_ok() {
                return Ok(id.to_owned());
            }
            Err(std::io::Error::other(format!(
                "{} does not hold a server id",
                path.display()
            )))
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            let id = uuid::Uuid::now_v7().to_string();
            write_atomic(&path, format!("{id}\n").as_bytes(), 0o600)?;
            Ok(id)
        }
        Err(e) => Err(e),
    }
}

/// Writes `bytes` to a temporary file with `mode` (0600, or 0700 for an
/// executable; owner-only on Windows either way), then renames it over
/// `path`, so readers never see a partial file.
pub fn write_atomic(path: &Path, bytes: &[u8], mode: u32) -> std::io::Result<()> {
    use std::io::Write;
    debug_assert!(mode == 0o600 || mode == 0o700, "private modes only");
    let tmp = path.with_extension(format!("tmp-{}", uuid::Uuid::now_v7().simple()));
    let result = (|| {
        let mut file = noli_platform::fs::PrivateOpenOptions::new()
            .write(true)
            .create_new(true)
            .executable(mode & 0o100 != 0)
            .open(&tmp)?;
        file.write_all(bytes)?;
        file.sync_all()?;
        std::fs::rename(&tmp, path)
    })();
    if result.is_err() {
        let _ = std::fs::remove_file(&tmp);
    }
    result
}

#[cfg(test)]
#[allow(clippy::expect_used)]
mod tests {
    use super::*;

    #[test]
    fn server_id_is_created_once_and_kept() {
        let dir = tempfile::tempdir().expect("tempdir");
        let paths = ServerPaths::new(dir.path().into(), dir.path().into());
        let first = server_id(&paths).expect("id");
        assert_eq!(server_id(&paths).expect("id"), first);
        std::fs::write(paths.server_id(), "garbage").expect("write");
        assert!(server_id(&paths).is_err(), "never silently replaced");
    }

    /// `~//repo` names `repo` in the home folder, as `$HOME//repo` does;
    /// neither repeated separators nor a drive leave the home folder.
    #[test]
    fn home_relative_paths_stay_under_home() {
        let home = std::env::temp_dir().join("home");
        assert_eq!(under_home(&home, ""), home);
        assert_eq!(under_home(&home, "repo"), home.join("repo"));
        assert_eq!(under_home(&home, "/repo"), home.join("repo"));
        assert_eq!(under_home(&home, "//a//b"), home.join("a").join("b"));
        #[cfg(windows)]
        {
            assert_eq!(under_home(&home, r"\repo"), home.join("repo"));
            assert!(under_home(&home, r"C:\x").starts_with(&home));
        }
    }

    /// Windows state lives in machine-local AppData, never the roaming
    /// profile or a `.noli` folder in the user's home.
    #[cfg(windows)]
    #[test]
    fn windows_defaults_are_in_local_app_data() {
        let local = std::env::var_os("LOCALAPPDATA").map(PathBuf::from).expect("LOCALAPPDATA");
        assert_eq!(noli_root().expect("root"), local.join("Noli"));
    }
}
