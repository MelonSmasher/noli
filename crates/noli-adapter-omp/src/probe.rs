//! Finding `omp` and reading its version, for the app's provider status.

use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::time::Duration;

use tokio::process::Command;

const PROBE_TIMEOUT: Duration = Duration::from_secs(10);

/// Process-only provider for credential-free readiness probes. Never called or saved.
pub const READINESS_EXTENSION: &str = r#"export default function noliSetup(pi: any): void {
  pi.registerProvider("noli-setup", {
    baseUrl: "http://127.0.0.1:9/v1",
    api: "openai-completions",
    apiKey: "noli-setup",
    models: [{
      id: "readiness", name: "Noli readiness", reasoning: false, input: ["text"],
      cost: { input: 0, output: 0, cacheRead: 0, cacheWrite: 0 },
      contextWindow: 1024, maxTokens: 16,
    }],
  });
}
"#;

/// Whether `omp` can be used, for the app's provider status.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ProbeResult {
    Available { version: String },
    NotInstalled { detail: String },
    Error { detail: String },
}

/// Finds `omp` (at `binary`, or on this process's `PATH`) and runs
/// `omp --version`.
pub async fn probe(binary: Option<&Path>) -> ProbeResult {
    probe_with_path(binary, None).await
}

/// [`probe`] searching `path` (usually the login shell's `PATH`) when set,
/// else this process's `PATH`; `omp --version` runs with that `PATH` too,
/// matching what [`LocalLauncher`](crate::LocalLauncher) does.
pub async fn probe_with_path(binary: Option<&Path>, path: Option<OsString>) -> ProbeResult {
    let path = path.or_else(|| std::env::var_os("PATH"));
    probe_with(binary, path, PROBE_TIMEOUT).await
}

async fn probe_with(
    binary: Option<&Path>,
    path_var: Option<OsString>,
    limit: Duration,
) -> ProbeResult {
    let program = match resolve_binary(binary, path_var.clone()) {
        Ok(program) => program,
        Err(detail) => return ProbeResult::NotInstalled { detail },
    };
    let mut command = Command::new(&program);
    if let Some(path) = path_var {
        command.env("PATH", path);
    }
    command
        .arg("--version")
        .stdin(Stdio::null())
        .kill_on_drop(true);
    let output = match tokio::time::timeout(limit, command.output()).await {
        Ok(Ok(output)) => output,
        Ok(Err(e)) if e.kind() == std::io::ErrorKind::NotFound => {
            return ProbeResult::NotInstalled {
                detail: format!("{}: {e}", program.display()),
            };
        }
        Ok(Err(e)) => {
            return ProbeResult::Error {
                detail: format!("run {} --version: {e}", program.display()),
            };
        }
        Err(_) => {
            return ProbeResult::Error {
                detail: format!(
                    "{} --version did not finish within {limit:?}",
                    program.display()
                ),
            };
        }
    };
    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr);
        let first = stderr.lines().next().unwrap_or("").trim();
        return ProbeResult::Error {
            detail: format!(
                "omp --version failed ({}): {}",
                output.status,
                truncate(first)
            ),
        };
    }
    match parse_version(&String::from_utf8_lossy(&output.stdout)) {
        Some(version) => ProbeResult::Available { version },
        None => ProbeResult::Error {
            detail: format!(
                "unrecognized omp --version output: {:?}",
                truncate(&String::from_utf8_lossy(&output.stdout))
            ),
        },
    }
}

fn truncate(text: &str) -> &str {
    let end = text.char_indices().nth(200).map_or(text.len(), |(i, _)| i);
    &text[..end]
}

/// `omp --version` prints `omp/<version>`. Accepts a bare version too.
fn parse_version(stdout: &str) -> Option<String> {
    let line = stdout.lines().map(str::trim).find(|l| !l.is_empty())?;
    let version = line.strip_prefix("omp/").unwrap_or(line);
    let well_formed = version.starts_with(|c: char| c.is_ascii_digit())
        && version
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | '+'));
    well_formed.then(|| version.to_owned())
}

/// `binary` if given (it must exist), else the first `omp` on `path_var`.
pub(crate) fn resolve_binary(
    binary: Option<&Path>,
    path_var: Option<OsString>,
) -> Result<PathBuf, String> {
    if let Some(binary) = binary {
        return if binary.is_file() {
            Ok(binary.to_owned())
        } else {
            Err(format!("{} does not exist", binary.display()))
        };
    }
    let path_var = path_var.ok_or_else(|| "PATH is not set".to_owned())?;
    std::env::split_paths(&path_var)
        .find_map(|dir| noli_platform::fs::executable_in(&dir, "omp"))
        .ok_or_else(|| "omp was not found on PATH".to_owned())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A temp dir holding an executable `omp` shell script with `body`. Unix
    /// only: the fixtures are `sh` scripts.
    ///
    /// A child shell writes the script. If this multithreaded test process held
    /// the write descriptor, another test's concurrent fork could inherit it
    /// until that child execs, and running the script would fail with ETXTBSY.
    #[cfg(unix)]
    fn fake_omp(body: &str) -> tempfile::TempDir {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("omp");
        let mut writer = std::process::Command::new("sh")
            .args(["-c", "cat > \"$1\" && chmod 755 \"$1\"", "sh"])
            .arg(&path)
            .stdin(Stdio::piped())
            .spawn()
            .expect("spawn script writer");
        std::io::Write::write_all(writer.stdin.as_mut().expect("writer stdin"), format!("#!/bin/sh\n{body}\n").as_bytes())
            .expect("write script");
        drop(writer.stdin.take());
        assert!(writer.wait().expect("script writer").success(), "script writer failed");
        dir
    }

    async fn probe_on_path(dir: &Path) -> ProbeResult {
        probe_with(
            None,
            Some(dir.as_os_str().to_owned()),
            Duration::from_secs(5),
        )
        .await
    }

    #[test]
    fn version_output_parsing() {
        assert_eq!(parse_version("omp/18.4.5\n").as_deref(), Some("18.4.5"));
        assert_eq!(
            parse_version("\n  2.0.0-beta.1\n").as_deref(),
            Some("2.0.0-beta.1")
        );
        assert_eq!(parse_version("usage: omp [options]"), None);
        assert_eq!(parse_version(""), None);
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn probe_finds_omp_on_path_and_reads_its_version() {
        let dir = fake_omp(r#"[ "$1" = --version ] && echo omp/18.4.5"#);
        assert_eq!(
            probe_on_path(dir.path()).await,
            ProbeResult::Available {
                version: "18.4.5".into()
            }
        );
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn probe_uses_an_explicit_binary_over_path() {
        let dir = fake_omp("echo omp/9.9.9");
        let explicit = dir.path().join("omp");
        let result = probe_with(
            Some(&explicit),
            Some(OsString::new()),
            Duration::from_secs(5),
        )
        .await;
        assert_eq!(
            result,
            ProbeResult::Available {
                version: "9.9.9".into()
            }
        );
    }

    #[tokio::test]
    async fn probe_reports_not_installed_when_omp_is_missing() {
        let empty = tempfile::tempdir().expect("tempdir");
        assert!(matches!(
            probe_on_path(empty.path()).await,
            ProbeResult::NotInstalled { .. }
        ));
        let missing = empty.path().join("omp");
        let result = probe_with(Some(&missing), None, Duration::from_secs(5)).await;
        assert!(
            matches!(result, ProbeResult::NotInstalled { .. }),
            "{result:?}"
        );
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn probe_reports_an_error_for_bad_output_or_failure() {
        let garbage = fake_omp("echo 'Segmentation fault'");
        assert!(matches!(
            probe_on_path(garbage.path()).await,
            ProbeResult::Error { .. }
        ));
        let failing = fake_omp("echo boom >&2; exit 2");
        match probe_on_path(failing.path()).await {
            ProbeResult::Error { detail } => assert!(detail.contains("boom"), "{detail}"),
            other => panic!("expected error, got {other:?}"),
        }
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn probe_times_out_on_a_hung_binary() {
        // A shell builtin wait, not `sleep`: the probe's PATH holds only the fixture directory.
        let dir = fake_omp("while :; do :; done");
        let result = probe_with(
            None,
            Some(dir.path().as_os_str().to_owned()),
            Duration::from_millis(200),
        )
        .await;
        match result {
            ProbeResult::Error { detail } => assert!(detail.contains("did not finish"), "{detail}"),
            other => panic!("expected a timeout, got {other:?}"),
        }
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn local_launcher_finds_omp_on_its_own_path_and_passes_it_on() {
        use tokio::io::AsyncReadExt;

        let dir = fake_omp(r#"printf '%s|%s' "$PATH" "$*""#);
        let path = Some(dir.path().as_os_str().to_owned());
        assert!(
            std::env::var_os("PATH")
                .is_none_or(|p| !std::env::split_paths(&p).any(|d| d == dir.path())),
            "the temp dir must not be on the process PATH"
        );
        let launcher = crate::LocalLauncher { binary: None, path };
        let mut child = crate::Launcher::launch(
            &launcher,
            crate::LaunchCommand {
                binary: None,
                args: vec!["--mode".into(), "rpc-ui".into()],
                working_dir: dir.path().to_owned(),
                env: Vec::new(),
                env_remove: Vec::new(),
            },
        )
        .await
        .expect("launch");
        let mut out = String::new();
        child
            .stdout
            .take()
            .expect("stdout")
            .read_to_string(&mut out)
            .await
            .expect("read");
        assert_eq!(out, format!("{}|--mode rpc-ui", dir.path().display()));
    }
}
