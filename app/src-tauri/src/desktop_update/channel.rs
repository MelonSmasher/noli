use std::path::{Path, PathBuf};

use noli_update_manifest::Target;
use serde::Serialize;
use tauri::{AppHandle, Manager, utils::config::BundleType};

/// The package format this build replaces in place.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Package { AppImage, MacApp, Nsis }

impl Package {
    pub fn backup_name(self) -> &'static str {
        match self {
            Self::AppImage => "previous.AppImage",
            Self::MacApp => "previous.app",
            Self::Nsis => "previous",
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct Install {
    pub package: Package,
    /// The outer AppImage file, the `.app` bundle or the NSIS install folder.
    pub root: PathBuf,
    /// The running executable: the AppImage itself, or the binary inside `root`.
    pub executable: PathBuf,
}

impl Install {
    #[cfg(any(target_os = "linux", test))]
    pub fn appimage(path: PathBuf) -> Self {
        Self { package: Package::AppImage, executable: path.clone(), root: path }
    }
}

#[derive(Clone, Debug, Serialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub(super) enum InstallChannel {
    /// `requires_admin`: macOS asks for an administrator to replace a bundle the user can't write.
    #[serde(rename = "self")]
    SelfInstall { #[serde(skip)] install: Install, requires_admin: bool },
    Link { reason: &'static str },
    Managed { reason: &'static str },
}

impl InstallChannel {
    pub fn can_install(&self) -> bool {
        matches!(self, Self::SelfInstall { .. })
    }

    pub fn install(&self) -> Option<&Install> {
        match self {
            Self::SelfInstall { install, .. } => Some(install),
            _ => None,
        }
    }
}

#[derive(Clone, Copy, Debug)]
#[cfg_attr(not(test), allow(dead_code))]
enum Access { Writable, NeedsAdmin, Invalid, ReadOnlyFile, ReadOnlyParent, Translocated, ReadOnlyVolume, OutsideProfile }

/// Startup facts detection needs, captured from the app without filesystem work.
#[derive(Clone)]
pub(super) struct Probe {
    bundle: Option<BundleType>,
    #[cfg_attr(not(target_os = "linux"), allow(dead_code))]
    appimage: Option<PathBuf>,
    /// The app's local data folder; macOS and Windows keep their update journal here.
    pub data: Option<PathBuf>,
    /// The user's local application data root. Per-user NSIS installs live below it.
    #[cfg_attr(not(windows), allow(dead_code))]
    profile: Option<PathBuf>,
}

impl Probe {
    pub fn capture(handle: &AppHandle) -> Self {
        #[cfg(target_os = "linux")]
        let appimage = handle.env().appimage.clone().map(PathBuf::from);
        #[cfg(not(target_os = "linux"))]
        let appimage = None;
        Self {
            bundle: tauri::utils::platform::bundle_type(), appimage,
            data: handle.path().app_local_data_dir().ok(),
            profile: handle.path().local_data_dir().ok(),
        }
    }
}

pub(super) struct Detected {
    pub target: Option<Target>,
    pub channel: InstallChannel,
    /// The recognised installation even when it can't self-install; its journal may need recovery.
    pub install: Option<Install>,
}

fn classify(bundle: Option<&BundleType>, target: Option<Target>, flatpak: bool, located: Option<(Install, Access)>) -> InstallChannel {
    let expected = match bundle {
        _ if flatpak => return InstallChannel::Managed { reason: "This installation is managed by Flatpak. Install the Noli Flatpak bundle with `flatpak install`." },
        None => return InstallChannel::Link { reason: "This is a development or source build. Open the release to download Noli." },
        Some(BundleType::AppImage) => Package::AppImage,
        Some(BundleType::App | BundleType::Dmg) => Package::MacApp,
        Some(BundleType::Nsis) => Package::Nsis,
        Some(_) => return InstallChannel::Link { reason: "This install target does not support in-app installation. Use its package manager or the release page." },
    };
    if target.is_none() {
        return InstallChannel::Link { reason: "This platform has no in-app updates. Use the installer on the release page." };
    }
    let unlocated = match expected {
        Package::AppImage => "Noli did not start from an outer AppImage file.",
        Package::MacApp => "Noli did not start from its app bundle. Open Noli.app, then check again.",
        Package::Nsis => "Noli did not start from its installed folder. Use the installer on the release page.",
    };
    let Some((install, access)) = located.filter(|(install, _)| install.package == expected) else {
        return InstallChannel::Link { reason: unlocated };
    };
    let reason = match access {
        Access::Writable => return InstallChannel::SelfInstall { install, requires_admin: false },
        Access::NeedsAdmin => return InstallChannel::SelfInstall { install, requires_admin: true },
        Access::ReadOnlyFile => "The outer AppImage is read-only. Download the release and replace it manually.",
        Access::ReadOnlyParent => "The AppImage directory is read-only. Download the release and replace it manually.",
        Access::Translocated => "macOS is running Noli from a temporary copy. Move Noli to your Applications folder, open it from there, then update.",
        Access::ReadOnlyVolume => "Noli is running from a read-only volume such as its disk image. Copy Noli to your Applications folder, open it from there, then update.",
        Access::OutsideProfile => "Noli is installed outside your user profile. Download the installer from the release page.",
        Access::Invalid => unlocated,
    };
    InstallChannel::Link { reason }
}

#[cfg(target_os = "linux")]
fn canonical_location(path: &Path) -> Option<PathBuf> {
    if !path.is_absolute() { return None; }
    // The last component can be missing after an interrupted replacement.
    path.canonicalize().ok().or_else(|| Some(path.parent()?.canonicalize().ok()?.join(path.file_name()?)))
}

#[cfg(target_os = "linux")]
fn locate(probe: &Probe) -> Option<(Install, Access)> {
    use nix::fcntl::AtFlags;
    use nix::unistd::{AccessFlags, faccessat, geteuid};
    use std::os::unix::fs::MetadataExt;

    let path = canonical_location(probe.appimage.as_deref()?)?;
    let access = (|| {
        let Ok(file) = path.metadata() else { return Access::Invalid; };
        if !file.is_file() { return Access::Invalid; }
        let Some(dir) = path.parent() else { return Access::Invalid; };
        let Ok(parent) = dir.metadata() else { return Access::Invalid; };
        let writable = |path: &Path, flags| faccessat(nix::fcntl::AT_FDCWD, path, flags, AtFlags::AT_EACCESS).is_ok();
        if file.permissions().readonly() || !writable(&path, AccessFlags::W_OK) {
            return Access::ReadOnlyFile;
        }
        let uid = geteuid().as_raw();
        let sticky_parent = parent.mode() & 0o1000 != 0 && uid != 0 && uid != file.uid() && uid != parent.uid();
        if sticky_parent || parent.permissions().readonly() || !writable(dir, AccessFlags::W_OK | AccessFlags::X_OK) {
            return Access::ReadOnlyParent;
        }
        Access::Writable
    })();
    Some((Install::appimage(path), access))
}

/// `…/Noli.app/Contents/MacOS/noli-app` → `…/Noli.app`.
#[cfg_attr(not(any(target_os = "macos", test)), allow(dead_code))]
fn app_bundle(executable: &Path) -> Option<PathBuf> {
    let macos = executable.parent().filter(|dir| dir.file_name().is_some_and(|name| name == "MacOS"))?;
    let contents = macos.parent().filter(|dir| dir.file_name().is_some_and(|name| name == "Contents"))?;
    contents.parent().filter(|bundle| bundle.extension().is_some_and(|ext| ext == "app")).map(Path::to_path_buf)
}

#[cfg(target_os = "macos")]
fn locate(_: &Probe) -> Option<(Install, Access)> {
    use std::{ffi::CString, os::unix::ffi::OsStrExt};

    let executable = tauri::utils::platform::current_exe().ok()?.canonicalize().ok()?;
    let root = app_bundle(&executable)?;
    let install = Install { package: Package::MacApp, root, executable };
    let path = |path: &Path| CString::new(path.as_os_str().as_bytes()).ok();
    let access = (|| {
        // Gatekeeper runs a quarantined app from a randomized read-only copy.
        if install.root.components().any(|part| part.as_os_str() == "AppTranslocation") { return Access::Translocated; }
        let (Some(bundle), Some(parent)) = (path(&install.root), install.root.parent().and_then(path)) else { return Access::Invalid; };
        if !install.root.symlink_metadata().is_ok_and(|bundle| bundle.is_dir()) { return Access::Invalid; }
        // SAFETY: a zeroed statfs is a valid out-parameter; both paths are NUL-terminated.
        let mut volume = unsafe { std::mem::zeroed::<libc::statfs>() };
        if unsafe { libc::statfs(bundle.as_ptr(), &mut volume) } != 0 { return Access::Invalid; }
        if volume.f_flags & libc::MNT_RDONLY as u32 != 0 { return Access::ReadOnlyVolume; }
        // Moving the bundle needs write access to it and to its folder. Without
        // either, the updater asks macOS for an administrator instead.
        let writable = |path: &CString| unsafe { libc::access(path.as_ptr(), libc::W_OK | libc::X_OK) } == 0;
        if writable(&bundle) && writable(&parent) { Access::Writable } else { Access::NeedsAdmin }
    })();
    Some((install, access))
}

#[cfg(windows)]
fn locate(probe: &Probe) -> Option<(Install, Access)> {
    // NTFS is case-insensitive and the launch path keeps whatever spelling the
    // shortcut or shell used. Use the on-disk spelling so one install always
    // maps to one journal, lock and recorded install path.
    let canonical = tauri::utils::platform::current_exe().ok()?.canonicalize().ok()?;
    let executable = canonical.to_str().and_then(|path| path.strip_prefix(r"\\?\"))
        .filter(|path| !path.starts_with(r"UNC\")).map_or(canonical.clone(), PathBuf::from);
    let root = executable.parent()?.to_path_buf();
    // A per-user NSIS install updates without elevation. Anything else (for
    // example under Program Files) would need an administrator.
    let below = |path: &Path, base: &Path| path.to_string_lossy().to_lowercase().starts_with(&format!("{}\\", base.to_string_lossy().to_lowercase().trim_end_matches('\\')));
    let access = match &probe.profile {
        Some(profile) if below(&root, profile) => if root.is_dir() { Access::Writable } else { Access::Invalid },
        _ => Access::OutsideProfile,
    };
    Some((Install { package: Package::Nsis, root, executable }, access))
}

#[cfg(not(any(target_os = "linux", target_os = "macos", windows)))]
fn locate(_: &Probe) -> Option<(Install, Access)> { None }

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct FileIdentity {
    id: (u64, u64),
    size: u64,
    modified: (i64, i64),
}

/// Identifies the running executable, so a replacement made outside Noli is never overwritten.
pub(super) fn file_identity(path: &Path) -> Option<FileIdentity> {
    let file = path.symlink_metadata().ok().filter(std::fs::Metadata::is_file)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        Some(FileIdentity { id: (file.dev(), file.ino()), size: file.len(), modified: (file.mtime(), file.mtime_nsec()) })
    }
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        Some(FileIdentity { id: (file.creation_time(), 0), size: file.file_size(), modified: (i64::try_from(file.last_write_time()).ok()?, 0) })
    }
}

/// Blocking: reads the executable path and filesystem metadata.
pub(super) fn detect(probe: &Probe) -> Detected {
    let target = match std::env::consts::OS {
        "linux" => Target::current("appimage"),
        "macos" => Target::current("app"),
        "windows" => Target::current("nsis"),
        _ => None,
    };
    let located = locate(probe);
    let install = located.as_ref().map(|(install, _)| install.clone());
    let channel = classify(probe.bundle.as_ref(), target, Path::new("/.flatpak-info").exists(), located);
    Detected { target, channel, install }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn app() -> Install {
        Install { package: Package::MacApp, root: "/Applications/Noli.app".into(), executable: "/Applications/Noli.app/Contents/MacOS/noli-app".into() }
    }

    fn nsis() -> Install {
        Install { package: Package::Nsis, root: r"C:\Users\u\AppData\Local\Noli".into(), executable: r"C:\Users\u\AppData\Local\Noli\noli-app.exe".into() }
    }

    #[test]
    fn only_a_writable_supported_outer_appimage_can_self_install() {
        let appimage = Some(&BundleType::AppImage);
        let target = Some(Target::LinuxX86_64AppImage);
        let install = Install::appimage(PathBuf::from("/tmp/Noli.AppImage"));
        let writable = || Some((install.clone(), Access::Writable));
        assert!(classify(appimage, target, false, writable()).can_install());
        assert!(!classify(None, target, false, writable()).can_install());
        assert!(!classify(appimage, None, false, writable()).can_install());
        assert!(matches!(classify(appimage, target, true, writable()), InstallChannel::Managed { reason } if reason.contains("flatpak install")));
        for bundle in [BundleType::App, BundleType::Dmg, BundleType::Nsis, BundleType::Msi, BundleType::Deb, BundleType::Rpm] {
            assert!(!classify(Some(&bundle), target, false, writable()).can_install());
        }
        for access in [Access::ReadOnlyFile, Access::ReadOnlyParent, Access::Invalid] {
            assert!(!classify(appimage, target, false, Some((install.clone(), access))).can_install());
        }
    }

    #[test]
    fn mac_bundles_self_install_and_ask_for_an_administrator_only_when_needed() {
        let target = Some(Target::DarwinAarch64App);
        for bundle in [BundleType::App, BundleType::Dmg] {
            assert!(matches!(classify(Some(&bundle), target, false, Some((app(), Access::Writable))),
                InstallChannel::SelfInstall { requires_admin: false, install } if install == app()));
            assert!(matches!(classify(Some(&bundle), target, false, Some((app(), Access::NeedsAdmin))),
                InstallChannel::SelfInstall { requires_admin: true, .. }));
        }
        for (access, words) in [(Access::Translocated, "temporary copy"), (Access::ReadOnlyVolume, "disk image"), (Access::Invalid, "app bundle")] {
            assert!(matches!(classify(Some(&BundleType::App), target, false, Some((app(), access))), InstallChannel::Link { reason } if reason.contains(words)));
        }
        // Never hand a bundle to another package's installer.
        assert!(!classify(Some(&BundleType::Nsis), Some(Target::WindowsX86_64Nsis), false, Some((app(), Access::Writable))).can_install());
        assert!(!classify(Some(&BundleType::App), None, false, Some((app(), Access::Writable))).can_install());
    }

    #[test]
    fn only_per_user_nsis_installs_self_install() {
        let target = Some(Target::WindowsX86_64Nsis);
        assert!(classify(Some(&BundleType::Nsis), target, false, Some((nsis(), Access::Writable))).can_install());
        assert!(matches!(classify(Some(&BundleType::Nsis), target, false, Some((nsis(), Access::OutsideProfile))), InstallChannel::Link { reason } if reason.contains("outside your user profile")));
        assert!(!classify(Some(&BundleType::Msi), target, false, Some((nsis(), Access::Writable))).can_install());
    }

    #[test]
    fn app_bundle_requires_the_standard_layout() {
        assert_eq!(app_bundle(Path::new("/Applications/Noli.app/Contents/MacOS/noli-app")), Some(PathBuf::from("/Applications/Noli.app")));
        assert_eq!(app_bundle(Path::new("/Users/u/target/release/noli-app")), None);
        assert_eq!(app_bundle(Path::new("/Applications/Noli/Contents/MacOS/noli-app")), None);
    }
}
