//! Native repository lookup and shared local command helpers.

use noli_ui_api::{ForgeKind, ForgeOrigin};
use tokio_util::sync::CancellationToken;
use crate::ForgeError;
use crate::identity::parse_remote_url;
use crate::origins::{ResolvedRepository, RepositorySelector, parse_repository_response, repository_endpoint, repository_path};
use crate::runner::{Cmd, CmdOutput, Runner, first_line};
use crate::transport::{ApiRequest, ForgeRequester};


#[derive(Debug)]
pub struct RepositoryLookup {
    pub resolved: ResolvedRepository,
    pub https_url: Option<String>,
    pub ssh_url: Option<String>,
}

/// Uses only the supplied native requester; origin and actor selection belong to the caller.
pub async fn lookup(client: &(impl ForgeRequester + ?Sized), selector: &RepositorySelector, cancel: &CancellationToken) -> Result<RepositoryLookup, ForgeError> {
    let origin = client.origin();
    let response = client.request(ApiRequest::get(repository_endpoint(origin.provider, selector)?), cancel).await?;
    let value: serde_json::Value = response.json()?;
    let fetched_ms = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH)
        .ok().and_then(|elapsed| i64::try_from(elapsed.as_millis()).ok())
        .ok_or_else(|| ForgeError::Failed("System clock is outside the supported range.".into()))?;
    let resolved = parse_repository_response(origin, selector, &value, fetched_ms)?;
    let (https_field, ssh_field) = match origin.provider {
        ForgeKind::Github => ("clone_url", "ssh_url"),
        ForgeKind::Gitlab => ("http_url_to_repo", "ssh_url_to_repo"),
    };
    let https_url = clone_url(origin, &resolved.repository.path, value.get(https_field).and_then(|value| value.as_str()), false)?;
    let ssh_url = clone_url(origin, &resolved.repository.path, value.get(ssh_field).and_then(|value| value.as_str()), true)?;
    Ok(RepositoryLookup { resolved, https_url, ssh_url })
}

fn clone_url(origin: &ForgeOrigin, path: &str, value: Option<&str>, ssh: bool) -> Result<Option<String>, ForgeError> {
    let Some(value) = value.filter(|value| !value.is_empty()) else { return Ok(None); };
    let valid = if ssh {
        let safe_scheme = if value.contains("://") {
            url::Url::parse(value).is_ok_and(|url| matches!(url.scheme(), "ssh" | "git+ssh" | "ssh+git") && url.password().is_none() && url.query().is_none() && url.fragment().is_none())
        } else { value.contains('@') && !value.chars().any(char::is_whitespace) };
        safe_scheme && parse_remote_url(value).is_some_and(|remote| remote.path == path)
    } else {
        repository_path(origin, value).is_ok_and(|candidate| candidate == path)
    };
    if !valid { return Err(ForgeError::Failed("The forge returned an invalid clone URL for this repository.".into())); }
    Ok(Some(value.to_owned()))
}

pub(crate) async fn run(runner: &dyn Runner, cmd: Cmd) -> Result<CmdOutput, ForgeError> {
    let program = cmd.program.clone();
    let out = runner
        .run(cmd)
        .await
        .map_err(|e| ForgeError::Failed(format!("`{program}` could not run: {e}")))?;
    if out.timed_out {
        return Err(ForgeError::Failed(format!("`{program}` timed out.")));
    }
    if out.truncated {
        return Err(classify_failure(&program, &out));
    }
    if out.code == Some(127) {
        return Err(ForgeError::Failed(format!("`{program}` is not installed.")));
    }
    Ok(out)
}

/// Runs a CLI call that must succeed; failures are classified.
pub(crate) async fn run_ok(runner: &dyn Runner, cmd: Cmd) -> Result<CmdOutput, ForgeError> {
    let program = cmd.program.clone();
    let out = run(runner, cmd).await?;
    if out.success() {
        Ok(out)
    } else {
        Err(classify_failure(&program, &out))
    }
}

/// Maps a failed CLI call to an error class from its output.
pub fn classify_failure(program: &str, out: &CmdOutput) -> ForgeError {
    if out.truncated {
        return ForgeError::Failed(format!("`{program}` output exceeded its capture limit."));
    }
    let text = format!("{}\n{}", out.stderr_text(), out.stdout_text());
    let lower = text.to_lowercase();
    let line = text
        .lines()
        .map(str::trim)
        .find(|l| !l.is_empty() && !l.starts_with('{') && !l.eq_ignore_ascii_case("error"))
        .unwrap_or("")
        .trim_start_matches("ERROR:")
        .trim()
        .to_owned();
    let line = if line.is_empty() {
        format!("`{program}` failed.")
    } else {
        line
    };
    if lower.contains("rate limit")
        || lower.contains("http 429")
        || lower.contains("too many requests")
    {
        ForgeError::RateLimited { message: line, retry_after_ms: None }
    } else if lower.contains("401")
        || lower.contains("bad credentials")
        || lower.contains("auth login")
        || lower.contains("not logged")
        || lower.contains("no token")
    {
        ForgeError::Auth(line)
    } else if lower.contains("404")
        || lower.contains("could not resolve to a repository")
        || lower.contains("not found")
        || lower.contains("does not exist")
    {
        ForgeError::NotFound(line)
    } else {
        ForgeError::Failed(line)
    }
}

/// Percent-encodes everything except RFC 3986 unreserved characters.
pub(crate) fn encode_component(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for b in s.bytes() {
        if b.is_ascii_alphanumeric() || matches!(b, b'-' | b'.' | b'_' | b'~') {
            out.push(b as char);
        } else {
            out.push_str(&format!("%{b:02X}"));
        }
    }
    out
}



/// Rejects unsupported provider endpoints before credentials or commands are used.
pub(crate) fn require_host(forge: ForgeKind, host: &str) -> Result<(), ForgeError> {
    if crate::identity::retired_host(host) { return Err(ForgeError::Input("This forge provider is no longer supported. Local Git and plain web links still work.".into())); }
    let supported = match forge {
        ForgeKind::Github | ForgeKind::Gitlab => !host.is_empty() && !host.starts_with('-')
            && host.chars().all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | ':' | '[' | ']' | '_')),
    };
    if supported {
        Ok(())
    } else {
        Err(ForgeError::Input(format!(
            "The selected provider does not support host `{host}`. Use a supported repository URL."
        )))
    }
}


/// Drops `user@` from an http(s) URL's authority.
pub(crate) fn strip_userinfo(url: &str) -> String {
    if let Some((scheme, rest)) = url.split_once("://")
        && scheme.starts_with("http")
    {
        let (authority, path) = rest.split_once('/').unwrap_or((rest, ""));
        if let Some((_, host)) = authority.rsplit_once('@') {
            return format!("{scheme}://{host}/{path}");
        }
    }
    url.to_owned()
}

/// The first line of a failed command, for display.
pub(crate) fn failure_text(out: &CmdOutput) -> String {
    first_line(&out.stderr_text())
        .or_else(|| first_line(&out.stdout_text()))
        .unwrap_or_else(|| "failed".into())
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;

    fn out(code: i32, stdout: &str, stderr: &str) -> CmdOutput {
        CmdOutput {
            code: Some(code),
            stdout: stdout.as_bytes().to_vec(),
            stderr: stderr.as_bytes().to_vec(),
            timed_out: false,
            truncated: false,
        }
    }

    #[tokio::test]
    async fn truncated_command_output_never_becomes_an_authoritative_observation() {
        struct Truncated(i32);
        #[async_trait::async_trait]
        impl Runner for Truncated {
            async fn run(&self, _: Cmd) -> Result<CmdOutput, crate::RunError> {
                Ok(CmdOutput { code: Some(self.0), truncated: true, ..Default::default() })
            }
        }
        for code in [0, 1] {
            let runner = Truncated(code);
            assert_eq!(runner.run(Cmd::git(["config"])).await.unwrap().success(), code == 0);
            let error = run(&runner, Cmd::git(["config"])).await.unwrap_err();
            assert!(matches!(error, ForgeError::Failed(message) if message.contains("capture limit")));
        }
    }


    #[test]
    fn classifies_git_failures() {
        assert!(matches!(classify_failure("git", &out(1, "", "repository not found")), ForgeError::NotFound(_)));
        assert!(matches!(classify_failure("git", &out(1, "", "HTTP 429 too many requests")), ForgeError::RateLimited { retry_after_ms: None, .. }));
        assert!(matches!(classify_failure("git", &out(1, "", "HTTP 401 bad credentials")), ForgeError::Auth(_)));
    }

    #[test]
    fn encodes_nested_paths() {
        assert_eq!(encode_component("group/sub proj"), "group%2Fsub%20proj");
    }
}
