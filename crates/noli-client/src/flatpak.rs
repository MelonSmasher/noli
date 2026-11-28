//! Explicit host execution for the full-host Flatpak distribution.
//!
//! `org.freedesktop.Flatpak` access is deliberately required. It is not a
//! sandbox security boundary: agents and editors run as the logged-in host user.
//! Never pass shell-built commands or the sandbox's environment to host tools.

use std::path::{Path, PathBuf};
use std::process::Command;

pub fn active() -> bool {
    cfg!(target_os = "linux") && Path::new("/.flatpak-info").is_file()
}

/// Map a packaged resource to this running deployment's immutable host path.
/// Using `app-path` avoids copying executables into mutable user directories.
pub fn host_path(resource: &Path) -> std::io::Result<PathBuf> {
    let relative = resource.strip_prefix("/app").map_err(|_| {
        std::io::Error::new(std::io::ErrorKind::InvalidInput, "Flatpak resources must be under /app")
    })?;
    if relative.components().any(|part| part == std::path::Component::ParentDir) {
        return Err(std::io::Error::new(std::io::ErrorKind::InvalidInput, "Flatpak resource paths cannot traverse parents"));
    }
    let info = noli_platform::fs::read_to_string("/.flatpak-info")?;
    deployment_path(&info).map(|root| root.join(relative))
}

fn deployment_path(info: &str) -> std::io::Result<PathBuf> {
    let mut instance = false;
    for line in info.lines() {
        let line = line.trim();
        if line.starts_with('[') {
            instance = line == "[Instance]";
        } else if instance && let Some(value) = line.strip_prefix("app-path=") {
            let path = PathBuf::from(value);
            if path.is_absolute() && !path.components().any(|p| p == std::path::Component::ParentDir) {
                return Ok(path);
            }
        }
    }
    Err(std::io::Error::new(std::io::ErrorKind::InvalidData, "Flatpak deployment app-path is missing or invalid"))
}

/// Flatpak's session helper supplies the host environment. Only explicit
/// `--env` arguments should override it, never inherited sandbox PATH/XDG vars.
pub fn host_command() -> Command {
    let mut command = Command::new("/usr/bin/flatpak-spawn");
    command.arg("--host").arg("--directory=/");
    command
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn deployment_requires_instance_absolute_path() {
        assert_eq!(deployment_path("[Application]\napp-path=/wrong\n[Instance]\napp-path=/var/lib/flatpak/app/files\n").unwrap(), PathBuf::from("/var/lib/flatpak/app/files"));
        assert!(deployment_path("[Instance]\napp-path=relative\n").is_err());
        assert!(deployment_path("[Instance]\napp-path=/tmp/../other\n").is_err());
        assert!(deployment_path("[Application]\napp-path=/wrong\n").is_err());
    }
}
