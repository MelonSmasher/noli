//! Locate the app's local `noli-server-<os>-<arch>` resource. Remote servers
//! are installed independently and reached only after explicit mesh pairing.

use std::path::PathBuf;

/// The bundled local server's resource directory.
#[derive(Debug)]
pub struct BundledServers {
    dir: PathBuf,
}

impl BundledServers {
    /// `dir` is the app's resource directory (or `NOLI_SERVER_BUNDLE_DIR`).
    pub fn new(dir: impl Into<PathBuf>) -> Self {
        Self { dir: dir.into() }
    }

    /// The server for `os`/`arch` (already normalised, see
    /// [`normalize_platform`]), or why there is none.
    pub fn get(&self, os: &str, arch: &str) -> Result<PathBuf, String> {
        let suffix = if os == "windows" { ".exe" } else { "" };
        let path = self.dir.join(format!("noli-server-{os}-{arch}{suffix}"));
        if !path.is_file() {
            return Err(format!(
                "This Noli has no server for {os} {arch} (looked for {}).",
                path.display()
            ));
        }
        Ok(path)
    }

    /// The server for the machine this code runs on.
    pub fn this_device(&self) -> Result<PathBuf, String> {
        let (os, arch) = normalize_platform(std::env::consts::OS, std::env::consts::ARCH)?;
        self.get(os, arch)
    }
}

/// Maps `uname -s`/`uname -m` (or Rust's `std::env::consts`) to the bundle
/// names.
pub fn normalize_platform(os: &str, arch: &str) -> Result<(&'static str, &'static str), String> {
    let os_name = match os.to_ascii_lowercase().as_str() {
        "linux" => "linux",
        "darwin" | "macos" => "macos",
        "windows" | "win32" => "windows",
        other => return Err(format!("Noli's server doesn't run on {other}.")),
    };
    let arch_name = match arch.to_ascii_lowercase().as_str() {
        "x86_64" | "amd64" => "x86_64",
        "aarch64" | "arm64" => "aarch64",
        other => return Err(format!("Noli's server doesn't run on {other} processors.")),
    };
    Ok((os_name, arch_name))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn windows_bundle_uses_the_staged_executable_name() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("noli-server-windows-x86_64.exe");
        std::fs::write(&path, b"server").unwrap();
        let (os, arch) = normalize_platform("windows", "x86_64").unwrap();
        assert_eq!(BundledServers::new(dir.path()).get(os, arch).unwrap(), path);
        assert_eq!(normalize_platform("win32", "AMD64").unwrap(), ("windows", "x86_64"));
    }
}
