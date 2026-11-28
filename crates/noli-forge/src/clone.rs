//! `git clone` with progress and cancellation.
//!
//! The destination is an absolute folder on this machine. Checking it,
//! creating its parents and removing a partial clone use the filesystem
//! directly (on the blocking pool), so no shell or Unix tool is needed;
//! only `git clone` runs through the [`Runner`], in the destination's parent.

use std::path::{Path, PathBuf};
use std::time::Duration;

use noli_ui_api::CloneProgress;
use tokio_util::sync::CancellationToken;

use crate::ForgeError;
use crate::runner::{Cmd, Runner};

/// Splits `destination` into its parent and final component. It must be
/// absolute: `/…` on Unix, a drive or share (`C:\…`, `\\server\share\…`)
/// on Windows. A `~` is expanded by the caller.
fn split_destination(destination: &str) -> Result<(PathBuf, String), ForgeError> {
    let trimmed = destination.trim().trim_end_matches(std::path::is_separator);
    let name = trimmed.rsplit(std::path::is_separator).next().unwrap_or_default();
    if name.is_empty() || name == "." || name == ".." || name == "~" {
        return Err(ForgeError::Input(
            "Choose a destination folder name.".into(),
        ));
    }
    let path = Path::new(trimmed);
    let parent = path
        .parent()
        .filter(|_| path.is_absolute())
        .ok_or_else(|| ForgeError::Input("Choose an absolute destination folder.".into()))?;
    Ok((parent.to_owned(), name.to_owned()))
}

/// The folder name a clone of `url` gets by default.
pub fn clone_directory_name(url: &str) -> Option<String> {
    let path = crate::parse_remote_url(url)?.path;
    let name = path.rsplit('/').next()?.to_owned();
    (!name.is_empty()).then_some(name)
}

/// Runs filesystem work on the blocking pool.
async fn blocking<T: Send + 'static>(work: impl FnOnce() -> Result<T, ForgeError> + Send + 'static) -> Result<T, ForgeError> {
    tokio::task::spawn_blocking(work)
        .await
        .map_err(|_| ForgeError::Failed("The clone's filesystem worker failed.".into()))?
}

/// Whether `destination` exists, and if so whether it is an empty
/// directory. `Err` for a file or a non-empty directory. A missing parent
/// counts as missing: it will be created.
fn check_destination(destination: &Path) -> Result<bool, ForgeError> {
    // Follows links, as `test -e`/`test -d` do.
    let Ok(metadata) = std::fs::metadata(destination) else { return Ok(false) };
    if !metadata.is_dir() {
        return Err(ForgeError::Input(
            "The destination exists and is not a folder.".into(),
        ));
    }
    let mut entries = std::fs::read_dir(destination)
        .map_err(|error| ForgeError::Failed(format!("Could not read the destination folder: {error}")))?;
    if entries.next().is_some() {
        return Err(ForgeError::Input(
            "The destination folder is not empty.".into(),
        ));
    }
    Ok(true)
}

/// Removes a partial clone; an empty folder that existed before is made
/// again. Best effort: the clone's own error is what the caller reports.
async fn remove_partial(destination: PathBuf, existed: bool) {
    let _ = blocking(move || {
        let _ = std::fs::remove_dir_all(&destination);
        if existed {
            let _ = std::fs::create_dir(&destination);
        }
        Ok(())
    })
    .await;
}

/// Clones `url` into `destination`, which must not exist or be an empty
/// folder; missing parents are created. Progress is reported through
/// `on_progress` whenever its percentage changes. On cancel or failure the
/// partial clone is removed (an empty folder that existed before is kept).
///
/// Live progress needs a runner that implements
/// [`Runner::run_streaming`]; otherwise only the start and end are seen.
pub async fn clone(
    runner: &dyn Runner,
    url: &str,
    destination: &str,
    on_progress: &mut (dyn FnMut(CloneProgress) + Send),
    cancel: &CancellationToken,
) -> Result<(), ForgeError> {
    let (parent, name) = split_destination(destination)?;
    let target = parent.join(&name);
    let existed = {
        let (parent, target) = (parent.clone(), target.clone());
        blocking(move || {
            let existed = check_destination(&target)?;
            std::fs::create_dir_all(&parent)
                .map_err(|error| ForgeError::Failed(format!("Could not create {}: {error}", parent.display())))?;
            Ok(existed)
        })
        .await?
    };
    let parent = parent
        .into_os_string()
        .into_string()
        .map_err(|_| ForgeError::Input("The destination is not valid UTF-8.".into()))?;
    on_progress(CloneProgress::Running {
        detail: Some("Starting".into()),
        percent: Some(0),
    });
    let mut cmd = Cmd::git(["clone", "--progress", "--", url, &name])
        .cwd(parent.clone())
        .env("GIT_PROGRESS_DELAY", "0")
        .env("LC_ALL", "C")
        // No deadline: large clones take as long as they take; cancel stops them.
        .timeout(Duration::from_secs(24 * 3600));
    cmd.max_output = 256 * 1024;
    let mut last: Option<u8> = None;
    let mut tail: Vec<String> = Vec::new();
    let mut on_line = |line: &str| {
        if let Some((detail, percent)) = parse_clone_progress(line) {
            if last != Some(percent) {
                last = Some(percent);
                on_progress(CloneProgress::Running {
                    detail: Some(detail),
                    percent: Some(percent),
                });
            }
        } else if !line.trim().is_empty() {
            tail.push(line.trim().to_owned());
            if tail.len() > 4 {
                tail.remove(0);
            }
        }
    };
    let result = runner.run_streaming(cmd, &mut on_line, cancel).await;
    if cancel.is_cancelled() {
        remove_partial(target, existed).await;
        return Err(ForgeError::Cancelled("The clone was cancelled.".into()));
    }
    let out = match result {
        Ok(out) => out,
        Err(e) => {
            remove_partial(target, existed).await;
            return Err(ForgeError::Failed(format!("git could not run: {e}")));
        }
    };
    if out.success() {
        return Ok(());
    }
    remove_partial(target, existed).await;
    // Streaming runners already passed stderr to `on_line`; others didn't.
    if tail.is_empty() {
        tail = out
            .stderr_text()
            .lines()
            .filter(|l| parse_clone_progress(l).is_none() && !l.trim().is_empty())
            .map(|l| l.trim().to_owned())
            .collect();
        let keep = tail.len().saturating_sub(4);
        tail.drain(..keep);
    }
    let message = if tail.is_empty() {
        "git clone failed.".to_owned()
    } else {
        tail.join("\n")
    };
    Err(ForgeError::Failed(redact_urls(&message)))
}

/// Removes `user:password@` from any URL in `text`.
fn redact_urls(text: &str) -> String {
    text.split(' ')
        .map(|word| {
            let trimmed = word.trim_matches(['\'', '"']);
            if trimmed.contains("://") && trimmed.contains('@') {
                word.replace(trimmed, &crate::lookup::strip_userinfo(trimmed))
            } else {
                word.to_owned()
            }
        })
        .collect::<Vec<_>>()
        .join(" ")
}

/// Turns a `git clone --progress` line into a stage and an overall
/// percentage: receiving objects is 0-80%, resolving deltas 80-95%,
/// checking out files 95-100%. Other lines are `None`.
pub fn parse_clone_progress(line: &str) -> Option<(String, u8)> {
    let line = line.trim().trim_start_matches("remote:").trim();
    let (stage, rest) = line.split_once(':')?;
    let pct: u32 = rest.trim_start().split('%').next()?.trim().parse().ok()?;
    if pct > 100 {
        return None;
    }
    let (lo, span) = match stage {
        "Enumerating objects" | "Counting objects" | "Compressing objects" => (0, 0),
        "Receiving objects" => (0, 80),
        "Resolving deltas" => (80, 15),
        "Updating files" | "Checking out files" => (95, 5),
        _ => return None,
    };
    let overall = u8::try_from(lo + pct * span / 100).unwrap_or(100);
    Some((format!("{stage}: {pct}%"), overall))
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;

    #[test]
    fn progress_lines_map_to_overall_percent() {
        assert_eq!(
            parse_clone_progress("Receiving objects:  42% (420/1000), 1.20 MiB | 2.00 MiB/s"),
            Some(("Receiving objects: 42%".into(), 33))
        );
        assert_eq!(
            parse_clone_progress("Receiving objects: 100% (1000/1000), 3 MiB | 2 MiB/s, done."),
            Some(("Receiving objects: 100%".into(), 80))
        );
        assert_eq!(
            parse_clone_progress("Resolving deltas:  50% (5/10)")
                .unwrap()
                .1,
            87
        );
        assert_eq!(
            parse_clone_progress("Updating files: 100% (12/12), done.")
                .unwrap()
                .1,
            100
        );
        assert_eq!(
            parse_clone_progress("remote: Compressing objects:  10% (1/10)")
                .unwrap()
                .1,
            0
        );
        assert_eq!(parse_clone_progress("Cloning into 'x'..."), None);
        assert_eq!(
            parse_clone_progress("fatal: repository 'x' not found"),
            None
        );
        assert_eq!(parse_clone_progress("warning: 140% odd"), None);
    }

    #[test]
    fn destination_must_be_absolute_with_a_name() {
        let root = if cfg!(windows) { r"C:\" } else { "/" };
        let clones = Path::new(root).join("tmp").join("clones");
        assert_eq!(
            split_destination(&format!("{}/", clones.join("noli").display())).unwrap(),
            (clones.clone(), "noli".into())
        );
        assert_eq!(split_destination(&format!("{root}x")).unwrap(), (PathBuf::from(root), "x".into()));
        assert!(split_destination("~/Developer/x").is_err(), "the caller expands `~`");
        assert!(split_destination("relative/x").is_err());
        assert!(split_destination("x").is_err());
        assert!(split_destination(&format!("{}", clones.join("..").display())).is_err());
        #[cfg(windows)]
        {
            assert_eq!(split_destination(r"D:\src\noli").unwrap(), (PathBuf::from(r"D:\src"), "noli".into()));
            assert_eq!(split_destination("D:/src/noli").unwrap().1, "noli");
            assert!(split_destination(r"\src\noli").is_err(), "no drive");
            assert!(split_destination(r"D:noli").is_err(), "drive-relative");
        }
    }

    /// A clone into a folder that is not empty is refused before Git runs;
    /// one into an empty folder or a missing path with missing parents is
    /// allowed, and the parents are made.
    #[tokio::test]
    async fn destinations_are_checked_and_parents_made_without_a_shell() {
        struct Refuse;
        #[async_trait::async_trait]
        impl Runner for Refuse {
            async fn run(&self, _: Cmd) -> Result<crate::CmdOutput, crate::RunError> {
                Err(crate::RunError("git is not reached in this test".into()))
            }
        }
        let root = tempfile::tempdir().unwrap();
        let busy = root.path().join("busy");
        std::fs::create_dir(&busy).unwrap();
        std::fs::write(busy.join("file"), "x").unwrap();
        let file = root.path().join("file");
        std::fs::write(&file, "x").unwrap();
        let cancel = CancellationToken::new();
        for (path, expected) in [(&busy, "not empty"), (&file, "not a folder")] {
            let error = clone(&Refuse, "https://example.invalid/r.git", path.to_str().unwrap(), &mut |_| {}, &cancel).await.unwrap_err();
            assert!(matches!(&error, ForgeError::Input(message) if message.contains(expected)), "{error:?}");
        }
        // Git fails to run: the parents stay, the partial clone is removed and
        // an empty folder that was there before is kept.
        let empty = root.path().join("empty");
        std::fs::create_dir(&empty).unwrap();
        let nested = root.path().join("a").join("b").join("r");
        for (path, kept) in [(&empty, true), (&nested, false)] {
            let error = clone(&Refuse, "https://example.invalid/r.git", path.to_str().unwrap(), &mut |_| {}, &cancel).await.unwrap_err();
            assert!(matches!(&error, ForgeError::Failed(message) if message.contains("git could not run")), "{error:?}");
            assert_eq!(path.is_dir(), kept, "{}", path.display());
            assert!(path.parent().unwrap().is_dir());
        }
    }

    #[test]
    fn clone_name_from_url() {
        assert_eq!(
            clone_directory_name("git@github.com:ExampleOrg/omp-noli.git").as_deref(),
            Some("omp-noli")
        );
        assert_eq!(
            clone_directory_name("ssh://git@git.example.com:2222/a/b/c.git").as_deref(),
            Some("c")
        );
    }

    #[test]
    fn error_text_drops_credentials() {
        assert_eq!(
            redact_urls("fatal: unable to access 'https://me:tok@host/r.git/': 403"),
            "fatal: unable to access 'https://host/r.git/': 403"
        );
    }
}
