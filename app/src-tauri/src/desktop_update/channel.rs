use std::path::{Path, PathBuf};

use noli_update_manifest::Target;
use serde::Serialize;
use tauri::utils::config::BundleType;

#[derive(Clone, Debug, Serialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub(super) enum InstallChannel {
    #[serde(rename = "self")]
    AppImage { #[serde(skip)] path: PathBuf },
    Link { reason: &'static str },
    Managed { reason: &'static str },
}

impl InstallChannel {
    pub fn can_install(&self) -> bool {
        matches!(self, Self::AppImage { .. })
    }

    pub fn install_path(&self) -> Option<&Path> {
        match self {
            Self::AppImage { path } => Some(path),
            _ => None,
        }
    }
}

#[derive(Clone, Copy)]
#[cfg_attr(not(any(target_os = "linux", test)), allow(dead_code))]
enum AppImageAccess { Writable, Invalid, ReadOnlyFile, ReadOnlyParent }

fn classify(bundle: Option<&BundleType>, target: Option<Target>, flatpak: bool, appimage: Option<(PathBuf, AppImageAccess)>) -> InstallChannel {
    let (reason, access) = match bundle {
        _ if flatpak => return InstallChannel::Managed { reason: "This installation is managed by Flatpak. Install the Noli Flatpak bundle with `flatpak install`." },
        None => ("This is a development or source build. Open the release to download Noli.", None),
        Some(BundleType::App | BundleType::Dmg | BundleType::Nsis | BundleType::Msi) => ("In-app installation is not enabled on macOS or Windows. Use the installer on the release page.", None),
        Some(BundleType::AppImage) if target.is_some_and(Target::self_install_enabled) => ("Noli did not start from an outer AppImage file.", appimage),
        Some(_) => ("This install target does not support in-app installation. Use its package manager or the release page.", None),
    };
    let reason = match access {
        Some((path, AppImageAccess::Writable)) => return InstallChannel::AppImage { path },
        Some((_, AppImageAccess::ReadOnlyFile)) => "The outer AppImage is read-only. Download the release and replace it manually.",
        Some((_, AppImageAccess::ReadOnlyParent)) => "The AppImage directory is read-only. Download the release and replace it manually.",
        _ => reason,
    };
    InstallChannel::Link { reason }
}

pub(super) fn canonical_location(path: &Path) -> Option<PathBuf> {
    if !path.is_absolute() { return None; }
    // The last component can be missing after an interrupted replacement.
    path.canonicalize().ok().or_else(|| Some(path.parent()?.canonicalize().ok()?.join(path.file_name()?)))
}

#[cfg(target_os = "linux")]
fn access(path: &Path) -> AppImageAccess {
    use nix::fcntl::AtFlags;
    use nix::unistd::{AccessFlags, faccessat, geteuid};
    use std::os::unix::fs::MetadataExt;

    if !path.is_absolute() { return AppImageAccess::Invalid; }
    let Ok(file) = path.metadata() else { return AppImageAccess::Invalid; };
    if !file.is_file() { return AppImageAccess::Invalid; }
    let Some(dir) = path.parent() else { return AppImageAccess::Invalid; };
    let Ok(parent) = dir.metadata() else { return AppImageAccess::Invalid; };
    let writable = |path: &Path, flags| faccessat(nix::fcntl::AT_FDCWD, path, flags, AtFlags::AT_EACCESS).is_ok();
    if file.permissions().readonly() || !writable(path, AccessFlags::W_OK) {
        return AppImageAccess::ReadOnlyFile;
    }
    let uid = geteuid().as_raw();
    let sticky_parent = parent.mode() & 0o1000 != 0 && uid != 0 && uid != file.uid() && uid != parent.uid();
    if sticky_parent || parent.permissions().readonly() || !writable(dir, AccessFlags::W_OK | AccessFlags::X_OK) {
        return AppImageAccess::ReadOnlyParent;
    }
    AppImageAccess::Writable
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) struct FileIdentity {
    device: u64,
    inode: u64,
    size: u64,
    modified: (i64, i64),
}

pub(super) fn file_identity(path: &Path) -> Option<FileIdentity> {
    #[cfg(target_os = "linux")]
    {
        use std::os::unix::fs::MetadataExt;
        let file = path.symlink_metadata().ok()?;
        file.is_file().then(|| FileIdentity { device: file.dev(), inode: file.ino(), size: file.len(), modified: (file.mtime(), file.mtime_nsec()) })
    }
    #[cfg(not(target_os = "linux"))]
    { let _ = path; None }
}

pub(super) fn detect(bundle: Option<BundleType>, appimage: Option<&Path>) -> (Option<Target>, InstallChannel) {
    let target = match std::env::consts::OS {
        "linux" => Target::current("appimage"),
        "macos" => Target::current("app"),
        "windows" => Target::current("nsis"),
        _ => None,
    };
    let image = appimage.and_then(canonical_location).map(|path| {
        #[cfg(target_os = "linux")]
        let access = access(&path);
        #[cfg(not(target_os = "linux"))]
        let access = AppImageAccess::Invalid;
        (path, access)
    });
    (target, classify(bundle.as_ref(), target, Path::new("/.flatpak-info").exists(), image))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_a_writable_supported_outer_appimage_can_self_install() {
        let appimage = Some(&BundleType::AppImage);
        let target = Some(Target::LinuxX86_64AppImage);
        let path = PathBuf::from("/tmp/Noli.AppImage");
        let writable = || Some((path.clone(), AppImageAccess::Writable));
        assert!(classify(appimage, target, false, writable()).can_install());
        assert!(!classify(None, target, false, writable()).can_install());
        assert!(!classify(appimage, None, false, writable()).can_install());
        assert!(matches!(classify(appimage, target, true, writable()), InstallChannel::Managed { reason } if reason.contains("flatpak install")));
        for bundle in [BundleType::App, BundleType::Dmg, BundleType::Nsis, BundleType::Msi, BundleType::Deb, BundleType::Rpm] {
            assert!(!classify(Some(&bundle), target, false, writable()).can_install());
        }
        for access in [AppImageAccess::ReadOnlyFile, AppImageAccess::ReadOnlyParent, AppImageAccess::Invalid] {
            assert!(!classify(appimage, target, false, Some((path.clone(), access))).can_install());
        }
    }
}
