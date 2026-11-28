//! Persisted, private projectless working directories. Their files survive
//! thread closure and deletion; only the operating system cleans temporary files.

use std::path::{Component, Path};

use noli_ui_api::{Workspace, WorkspaceKind};

use crate::runtime::{Failure, Result};

const RANDOM_LENGTH: usize = 16;

fn blocked(message: &str) -> Failure {
    Failure::conflict("temporary_workspace_blocked", message)
}

fn prefix(thread: &str) -> String {
    format!("noli-thread-{thread}-")
}

pub(crate) fn create(thread: &str) -> Result<Workspace> {
    let root = std::fs::canonicalize(std::env::temp_dir()).map_err(Failure::workspace_io)?;
    let name_prefix = prefix(thread);
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mut builder = tempfile::Builder::new();
        builder.prefix(&name_prefix).rand_bytes(RANDOM_LENGTH);
        builder.permissions(std::fs::Permissions::from_mode(0o700));
        let directory = builder.tempdir_in(root)
            .map_err(Failure::workspace_io)?;
        let path = directory.path().to_str().ok_or_else(|| {
            blocked("The system temporary directory path is not valid UTF-8.")
        })?.to_owned();
        inspect(directory.path())?;
        // A TempDir guard must not remove agent/user files when the thread closes.
        let _ = directory.keep();
        Ok(Workspace { kind: WorkspaceKind::Temporary, path, branch: None, base: None })
    }
    // Created private (an owner-only DACL) in the same call, never with the
    // temporary directory's inherited permissions.
    #[cfg(windows)]
    {
        let mut attempts = 0;
        let directory = loop {
            let random = uuid::Uuid::new_v4().simple().to_string();
            let candidate = root.join(format!("{name_prefix}{}", &random[..RANDOM_LENGTH]));
            match noli_platform::fs::create_private_dir(&candidate) {
                Ok(()) => break candidate,
                Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists && attempts < 16 => attempts += 1,
                Err(error) => return Err(Failure::workspace_io(error)),
            }
        };
        let checked = directory.to_str()
            .ok_or_else(|| blocked("The system temporary directory path is not valid UTF-8."))
            .map(str::to_owned)
            .and_then(|path| inspect(&directory).map(|()| path));
        match checked {
            Ok(path) => Ok(Workspace { kind: WorkspaceKind::Temporary, path, branch: None, base: None }),
            Err(error) => {
                let _ = std::fs::remove_dir(&directory);
                Err(error)
            }
        }
    }
}

fn inspect(path: &Path) -> Result<()> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        let metadata = std::fs::symlink_metadata(path).map_err(Failure::workspace_io)?;
        if metadata.file_type().is_symlink() || !metadata.is_dir() {
            return Err(blocked("The saved temporary workspace has been replaced with a symlink or non-directory."));
        }
        if metadata.uid() != nix::unistd::geteuid().as_raw() || metadata.mode() & 0o777 != 0o700 {
            return Err(blocked("The temporary workspace must be owned by this user with private directory permissions (0700)."));
        }
    }
    // One handle that doesn't follow links answers every question: with a
    // shared %TEMP%, another user could swap the folder for a junction to
    // one of this user's private folders between path-based checks.
    #[cfg(windows)]
    {
        let seen = noli_platform::fs::security_no_follow(path).map_err(Failure::workspace_io)?;
        if seen.link || !seen.directory {
            return Err(blocked("The saved temporary workspace has been replaced with a symlink or non-directory."));
        }
        if !seen.owned || !seen.private {
            return Err(blocked("The temporary workspace must be owned by this user and accessible only to it."));
        }
    }
    Ok(())
}

pub(crate) fn restore(thread: &str, workspace: &Workspace, has_project: bool) -> Result<()> {
    if has_project || workspace.branch.is_some() || workspace.base.is_some() {
        return Err(blocked("A temporary workspace cannot have a project or Git branch/base."));
    }
    let path = Path::new(&workspace.path);
    let root = std::fs::canonicalize(std::env::temp_dir()).map_err(Failure::workspace_io)?;
    let suffix = path.file_name().and_then(|name| name.to_str())
        .and_then(|name| name.strip_prefix(&prefix(thread)));
    if !path.is_absolute()
        || path.components().any(|part| matches!(part, Component::ParentDir | Component::CurDir))
        || path.parent() != Some(root.as_path())
        || !suffix.is_some_and(|suffix| suffix.len() == RANDOM_LENGTH && suffix.bytes().all(|byte| byte.is_ascii_alphanumeric()))
        || path.file_name().is_none_or(|name| path.as_os_str() != root.join(name).as_os_str())
    {
        return Err(blocked("The saved temporary workspace path is not a Noli-managed directory for this thread in the system temporary directory."));
    }
    match std::fs::symlink_metadata(path) {
        Ok(_) => return inspect(path),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {},
        Err(error) => return Err(Failure::workspace_io(error)),
    }
    // Never recurse or follow a replacement: an existing path must pass the
    // same ownership/type/permission checks, including a concurrent creator.
    #[cfg(unix)]
    let created = {
        use std::os::unix::fs::DirBuilderExt;
        std::fs::DirBuilder::new().mode(0o700).create(path)
    };
    #[cfg(windows)]
    let created = noli_platform::fs::create_private_dir(path);
    match created {
        Ok(()) => {},
        Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => {},
        Err(error) => return Err(Failure::workspace_io(error)),
    }
    inspect(path)
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use super::*;

    /// Lets everyone read `path`: mode 0755, or an Everyone grant.
    fn share(path: &Path) {
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o755)).unwrap();
        }
        #[cfg(windows)]
        {
            let granted = std::process::Command::new("icacls").arg(path).args(["/grant", "*S-1-1-0:(R)"]).output().unwrap();
            assert!(granted.status.success(), "{}", String::from_utf8_lossy(&granted.stdout));
        }
    }

    #[test]
    fn workspaces_are_created_private_and_a_shared_one_is_refused() {
        let thread = format!("private-{}", uuid::Uuid::new_v4().simple());
        let workspace = create(&thread).unwrap();
        let path = Path::new(&workspace.path);
        assert!(noli_platform::fs::is_private(path).unwrap());
        assert!(noli_platform::fs::is_owned_by_current_user(path).unwrap());
        restore(&thread, &workspace, false).unwrap();
        share(path);
        let error = restore(&thread, &workspace, false).unwrap_err();
        assert_eq!(error.to_ui("test").code, "temporary_workspace_blocked");
        std::fs::remove_dir(path).unwrap();
    }

    /// A saved workspace swapped for a junction to another of this user's
    /// private folders is refused: the checks read the junction itself.
    #[cfg(windows)]
    #[test]
    fn a_workspace_swapped_for_a_junction_is_refused() {
        let thread = format!("junction-{}", uuid::Uuid::new_v4().simple());
        let workspace = create(&thread).unwrap();
        let path = Path::new(&workspace.path);
        let target = tempfile::tempdir().unwrap();
        let private = target.path().join("private");
        noli_platform::fs::create_private_dir(&private).unwrap();
        std::fs::remove_dir(path).unwrap();
        let made = std::process::Command::new("cmd").arg("/c").arg("mklink").arg("/J").arg(path).arg(&private).output().unwrap();
        assert!(made.status.success(), "{}", String::from_utf8_lossy(&made.stderr));
        let error = restore(&thread, &workspace, false).unwrap_err();
        assert_eq!(error.to_ui("test").code, "temporary_workspace_blocked");
        std::fs::remove_dir(path).unwrap();
    }
}
