//! Bounded, read-only workspace context. Files are descriptor-pinned without links.
use std::io::Read;
use std::path::{Component, Path};
use cap_fs_ext::{DirExt, FollowSymlinks, OpenOptionsFollowExt};
use cap_std::fs::OpenOptions;
#[cfg(unix)]
use cap_std::fs::OpenOptionsExt;
use noli_core::ThreadId;
use noli_ui_api::{WorkspaceContext, WorkspaceContextRequest as Request};
use crate::runtime::{Failure, Result, Runtime};

pub(crate) const MAX_CONTEXT: usize = 128 << 10;
const MAX_SCAN: usize = 8 << 20;

pub(crate) fn open_file(root: &Path, path: &str) -> Result<cap_std::fs::File> {
    if !root.is_absolute() || path.is_empty() || path.len() > 4096 || path.contains('\0') {
        return Err(Failure::input("context.path", "Choose a workspace-relative regular file."));
    }
    let relative = Path::new(path);
    if relative.components().any(|part| !matches!(part, Component::Normal(_))) {
        return Err(Failure::input("context.path", "Absolute paths and parent traversal are not permitted."));
    }
    let mut directory = crate::workspace::open_root_nofollow(root).map_err(|error| match error {
        crate::workspace::RootError::NotCanonical => Failure::input("context.root", "Workspace root must be canonical."),
        crate::workspace::RootError::Io(error) => Failure::workspace_io(error),
    })?;
    let mut parts = relative.components().peekable();
    while let Some(Component::Normal(name)) = parts.next() {
        if parts.peek().is_some() {
            directory = directory.open_dir_nofollow(name).map_err(Failure::workspace_io)?;
        } else {
            let mut options = OpenOptions::new();
            // Unix: a FIFO must not block the open. Windows has no FIFOs.
            options.read(true).follow(FollowSymlinks::No);
            #[cfg(unix)]
            options.custom_flags(nix::libc::O_NONBLOCK);
            let file = directory.open_with(name, &options).map_err(Failure::workspace_io)?;
            if !file.metadata().map_err(Failure::workspace_io)?.is_file() {
                return Err(Failure::input("context.file", "Context reads require a regular file."));
            }
            return Ok(file);
        }
    }
    Err(Failure::input("context.path", "Choose a regular file."))
}

pub(crate) fn read_file(root: &Path, path: &str, start: Option<u32>, end: Option<u32>) -> Result<WorkspaceContext> {
    let first = start.unwrap_or(1);
    let last = end.unwrap_or(first.saturating_add(1999));
    if first == 0 || last < first || last - first >= 2000 || last > 1_000_000 {
        return Err(Failure::input("context.range", "Choose 1-based lines, at most 2000 per read and no later than line 1000000."));
    }
    let file = open_file(root, path)?;
    let mut bytes = Vec::new();
    file.take((MAX_SCAN + 1) as u64).read_to_end(&mut bytes).map_err(Failure::workspace_io)?;
    let scanned = bytes.len() <= MAX_SCAN;
    bytes.truncate(MAX_SCAN);
    let text = std::str::from_utf8(&bytes).map_err(|_| Failure::input("context.encoding", "File is not UTF-8 text or exceeds the scan boundary inside a UTF-8 character."))?;
    if text.contains('\0') { return Err(Failure::input("context.binary", "Binary files cannot be captured as source text.")); }
    let mut output = String::new();
    let mut line_end = None;
    let mut truncated = !scanned;
    for (index, line) in text.split_inclusive('\n').enumerate() {
        let number = index as u32 + 1;
        if number < first { continue; }
        if number > last { break; }
        if output.len() + line.len() > MAX_CONTEXT { truncated = true; break; }
        output.push_str(line);
        line_end = Some(number);
    }
    if line_end.is_none() && !scanned { return Err(Failure::input("context.scan_bound", "Requested range exceeds the 8 MiB scan budget.")); }
    Ok(WorkspaceContext { kind: "file".into(), path: Some(path.into()), text: output, truncated, line_start: Some(first), line_end })
}

impl Runtime {
    pub(crate) async fn workspace_context(&self, thread: &str, request: Request) -> Result<WorkspaceContext> {
        let root = self.core().thread(&ThreadId::new(thread))?.workspace.path;
        match request {
            Request::File { path, line_start, line_end } => tokio::task::spawn_blocking(move || read_file(Path::new(&root), &path, line_start, line_end)).await.map_err(|error| Failure::internal("context.task", error.to_string()))?,
        }
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;
    #[test]
    fn ranges_and_bounds() {
        let root = tempfile::tempdir().unwrap();
        let path = root.path().canonicalize().unwrap();
        std::fs::write(root.path().join("a"), "one\ntwo\nthree\n").unwrap();
        assert_eq!(read_file(&path, "a", Some(2), Some(2)).unwrap().text, "two\n");
        // Windows: the plain drive path (no `\\?\`) opens from the drive too.
        assert_eq!(read_file(dunce::simplified(&path), "a", Some(3), Some(3)).unwrap().text, "three\n");
        for (start, end) in [(0, 1), (2, 1), (1, 2001), (1_000_001, 1_000_001)] { assert!(read_file(&path, "a", Some(start), Some(end)).is_err()); }
        std::fs::write(root.path().join("big"), vec![b'x'; MAX_CONTEXT + 1]).unwrap();
        assert!(read_file(&path, "big", None, None).unwrap().truncated);
    }
    // Unix only: symbolic links need a privilege on Windows.
    #[cfg(unix)]
    #[test]
    fn traversal_links_and_nonregular_are_rejected() {
        let root = tempfile::tempdir().unwrap();
        let outside = tempfile::tempdir().unwrap();
        let path = root.path().canonicalize().unwrap();
        std::fs::write(outside.path().join("secret"), "private").unwrap();
        std::os::unix::fs::symlink(outside.path(), root.path().join("link")).unwrap();
        std::os::unix::fs::symlink(outside.path().join("secret"), root.path().join("file")).unwrap();
        for file in ["../secret", "/etc/passwd", "link/secret", "file", ".", ""] { assert!(open_file(&path, file).is_err(), "{file}"); }
        std::fs::create_dir(root.path().join("folder")).unwrap();
        assert!(open_file(&path, "folder").is_err());
    }
    /// Windows: a junction (no privilege needed) is refused on the way to
    /// the file and in the workspace root itself, as a link is on Unix.
    #[cfg(windows)]
    #[test]
    fn junctions_and_drive_relative_paths_are_rejected() {
        let root = tempfile::tempdir().unwrap();
        let outside = tempfile::tempdir().unwrap();
        let path = dunce::simplified(&root.path().canonicalize().unwrap()).to_owned();
        std::fs::write(outside.path().join("secret"), "private").unwrap();
        let made = std::process::Command::new("cmd").arg("/c").arg("mklink").arg("/J").arg(path.join("link")).arg(outside.path()).output().unwrap();
        assert!(made.status.success(), "{made:?}");
        for file in [r"link\secret", "link/secret", r"..\secret", r"C:\Windows\win.ini", "C:secret"] {
            assert!(open_file(&path, file).is_err(), "{file}");
        }
        assert!(open_file(&path.join("link"), "secret").is_err());
        assert!(open_file(Path::new(r"\Windows"), "win.ini").is_err(), "a root without a drive");
    }
}
