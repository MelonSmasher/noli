//! Repository identity from a checkout's remotes.

use noli_ui_api::{ForgeKind, ForgeOrigin, RepositoryIdentity};

use crate::runner::{Cmd, Runner};

/// A remote URL reduced to its host and path below the host.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RemoteLocation {
    /// Lowercased web authority; HTTP ports retained, SSH ports excluded.
    pub host: String,
    /// Original case, without leading/trailing slashes or `.git`.
    pub path: String,
}

impl RemoteLocation {
    /// Normalised `host/path`, lowercased.
    pub fn key(&self) -> String {
        format!("{}/{}", self.host, self.path).to_lowercase()
    }
}

/// Parses ssh, https, git and scp-style remote URLs without provider rewriting.
pub fn parse_remote_url(url: &str) -> Option<RemoteLocation> {
    let url = url.trim();
    let (host, path) = if let Some((scheme, rest)) = url.split_once("://") {
        if !matches!(
            scheme.to_ascii_lowercase().as_str(),
            "ssh" | "git+ssh" | "ssh+git" | "https" | "http" | "git"
        ) {
            return None;
        }
        let (authority, path) = rest.split_once('/').unwrap_or((rest, ""));
        let host_port = authority.rsplit_once('@').map_or(authority, |(_, h)| h);
        let host = match scheme.to_ascii_lowercase().as_str() {
            "http" => host_port.strip_suffix(":80").unwrap_or(host_port),
            "https" => host_port.strip_suffix(":443").unwrap_or(host_port),
            _ => strip_port(host_port),
        };
        (host, path)
    } else {
        // scp-like: [user@]host:path. A slash before the colon means a local path.
        let (head, path) = url.split_once(':')?;
        if head.contains('/') || head.is_empty() || path.starts_with("//") {
            return None;
        }
        let host = head.rsplit_once('@').map_or(head, |(_, h)| h);
        (host, path)
    };
    let host = host.to_ascii_lowercase();
    let path = path
        .split(['?', '#'])
        .next()
        .unwrap_or("")
        .trim_matches('/');
    let path = path
        .strip_suffix(".git")
        .unwrap_or(path)
        .trim_end_matches('/');
    if host.is_empty() || path.is_empty() {
        return None;
    }
    Some(RemoteLocation { host, path: path.to_owned() })
}

fn strip_port(host_port: &str) -> &str {
    if host_port.starts_with('[') {
        // [ipv6]:port
        return host_port
            .split_once(']')
            .map_or(host_port, |(h, _)| h.trim_start_matches('['));
    }
    host_port.split_once(':').map_or(host_port, |(h, _)| h)
}

// Never infer a supported provider for unsupported cloud hosts.
pub(crate) fn retired_host(host: &str) -> bool {
    let host = host.to_ascii_lowercase();
    let host = host.split(':').next().unwrap_or(&host);
    matches!(host, "bitbucket.org" | "dev.azure.com" | "ssh.dev.azure.com" | "vs-ssh.visualstudio.com") || host.ends_with(".visualstudio.com")
}


/// Provider evidence comes from an explicit origin registry or an exact public host.
pub fn classify_host(host: &str, origins: &[ForgeOrigin]) -> Option<ForgeKind> {
    if retired_host(host) { return None; }
    crate::origins::origin_for_ssh_host(host, origins).ok().flatten().map(|origin| origin.provider)
}

/// The remote to identify a checkout by: `upstream`, then `origin`, then the
/// first listed. Parses `git remote -v` output, fetch URLs only.
pub fn pick_remote(remote_v: &str) -> Option<(String, String)> {
    let remotes: Vec<(&str, &str)> = remote_v
        .lines()
        .filter_map(|line| {
            let (name, rest) = line.split_once(char::is_whitespace)?;
            let url = rest.trim().strip_suffix("(fetch)")?.trim();
            Some((name, url))
        })
        .collect();
    ["upstream", "origin"]
        .iter()
        .find_map(|want| remotes.iter().find(|(n, _)| n == want))
        .or_else(|| remotes.first())
        .map(|(n, u)| ((*n).to_owned(), (*u).to_owned()))
}

pub fn identity_from_url(remote: &str, url: &str, origins: &[ForgeOrigin]) -> Option<RepositoryIdentity> {
    let location = parse_remote_url(url)?;
    let web_url = (url.starts_with("http://") || url.starts_with("https://"))
        .then(|| format!("{}://{}/{}", if url.starts_with("http://") { "http" } else { "https" }, location.host, location.path));
    identity_from_location(remote, location, None, web_url.as_deref(), None, origins).ok()
}

fn identity_from_location(
    remote: &str, location: RemoteLocation, original_host: Option<&str>, web_url: Option<&str>, provider: Option<ForgeKind>, origins: &[ForgeOrigin],
) -> Result<RepositoryIdentity, crate::ForgeError> {
    let origin = if retired_host(&location.host) {
        if provider.is_some() { return Err(crate::ForgeError::Input("This forge provider is no longer supported.".into())); }
        None
    } else if let Some(web_url) = web_url {
        crate::origins::origin_for_url(web_url, provider, origins)?
    } else {
        let registered = crate::origins::origin_for_ssh_host(&location.host, origins)?;
        match (registered, provider) {
            (Some(origin), Some(provider)) if origin.provider != provider => return Err(crate::ForgeError::Input("Remote provider mapping disagrees with the registered origin.".into())),
            (Some(origin), _) => Some(origin),
            (None, Some(provider)) => Some(crate::origins::default_origin(provider, &format!("https://{}", location.host))?),
            (None, None) => None,
        }
    };
    // Preferences and historical review tuples retain their original logical locator.
    let key = original_host.map_or_else(|| location.key(), |host| format!("{host}/{}", location.path).to_lowercase());
    let path = match (origin.as_ref(), web_url) {
        (Some(origin), Some(url)) => crate::origins::repository_path(origin, url)?,
        _ => location.path,
    };
    if origin.is_some() { crate::origins::validate_path(&path)?; }
    let host = match origin.as_ref() {
        Some(origin) => reqwest::Url::parse(&origin.web_base).map_err(|_| crate::ForgeError::Input("Invalid registered forge origin.".into()))?.authority().to_owned(),
        None => location.host,
    };
    let canonical_url = origin.as_ref().map(|origin| format!("{}/{}", origin.web_base, path))
        .or_else(|| web_url.map(str::to_owned));
    Ok(RepositoryIdentity {
        forge: origin.as_ref().map(|origin| origin.provider), origin: origin.map(|origin| origin.id), stable: None,
        host, path, remote: remote.into(), key, web_url: canonical_url,
    })
}


/// Distinguishes absent remotes from local discovery/configuration failures.
pub async fn repository_identity_checked(
    runner: &dyn Runner, dir: &str, origins: &[ForgeOrigin],
) -> Result<Option<RepositoryIdentity>, crate::ForgeError> {
    let (remotes, _, _, _) = local_remotes(runner, dir, origins).await?;
    Ok(["upstream", "origin"].iter()
        .find_map(|name| remotes.iter().find(|r| r.remote == *name))
        .or_else(|| remotes.first()).cloned())
}

/// Review target, head repository and publication destination are separate.
#[derive(Debug, Clone)]
pub struct ReviewContext {
    pub head: RepositoryIdentity,
    pub target: RepositoryIdentity,
    pub branch: String,
    pub target_branch: Option<String>,
    pub publish_remote: Option<String>,
    pub candidates: Vec<RepositoryIdentity>,
}

/// One fresh Git observation, never retained between discoveries. Local Noli
/// mappings must not inherit a global mapping; branch/push preferences do.
#[derive(Debug, Default)]
struct GitConfig(std::collections::BTreeMap<String, String>);
impl GitConfig {
    async fn read(runner: &dyn Runner, dir: &str, local: bool, keys: &[String]) -> Result<Self, crate::ForgeError> {
        let mut pattern = String::from("^(");
        for (index, key) in keys.iter().enumerate() {
            if index != 0 { pattern.push('|'); }
            pattern.push_str(&regex::escape(key));
        }
        pattern.push_str(")$");
        let args = if local {
            vec!["config", "--local", "--null", "--get-regexp", &pattern]
        } else {
            vec!["config", "--null", "--get-regexp", &pattern]
        };
        let out = crate::lookup::run(runner, Cmd::git(args).cwd(dir)).await?;
        if out.code == Some(1) { return Ok(Self::default()); }
        if !out.success() { return Err(crate::lookup::classify_failure("git", &out)); }
        Ok(Self::parse(&out.stdout_text()))
    }
    fn parse(text: &str) -> Self {
        let mut values = std::collections::BTreeMap::new();
        for record in text.split_terminator('\0') {
            let (key, value) = record.split_once('\n').unwrap_or((record, ""));
            // --get returns the last value, including an empty override.
            values.insert(key.to_owned(), value.trim().to_owned());
        }
        Self(values)
    }
    fn get(&self, key: &str) -> Option<&str> {
        self.0.get(key).map(String::as_str).filter(|value| !value.is_empty())
    }
}

pub async fn mapped_identity(runner: &dyn Runner, dir: &str, remote: &str, url: &str, origins: &[ForgeOrigin]) -> Result<Option<RepositoryIdentity>, crate::ForgeError> {
    let keys = [format!("noli.remote.{remote}.weburl"), format!("noli.remote.{remote}.provider")];
    let config = GitConfig::read(runner, dir, true, &keys).await?;
    mapped_identity_with_config(runner, dir, remote, url, origins, &config).await
}

async fn mapped_identity_with_config(runner: &dyn Runner, dir: &str, remote: &str, url: &str, origins: &[ForgeOrigin], config: &GitConfig) -> Result<Option<RepositoryIdentity>, crate::ForgeError> {
    let mapping = config.get(&format!("noli.remote.{remote}.weburl"));
    let provider = config.get(&format!("noli.remote.{remote}.provider"))
        .map(|provider| match provider.to_ascii_lowercase().as_str() {
            "github" => Ok(ForgeKind::Github), "gitlab" => Ok(ForgeKind::Gitlab),
            _ => Err(crate::ForgeError::Input(format!("Unsupported provider mapping for remote {remote}."))),
        }).transpose()?;
    if let Some(mapping) = mapping {
        // Explicit web mappings take precedence over transport discovery.
        let parsed = reqwest::Url::parse(mapping).map_err(|_| crate::ForgeError::Input("Invalid forge mapping URL.".into()))?;
        if !matches!(parsed.scheme(), "http" | "https") || !parsed.username().is_empty() || parsed.password().is_some()
            || parsed.query().is_some() || parsed.fragment().is_some() || mapping.chars().any(char::is_whitespace)
        { return Err(crate::ForgeError::Input("Forge mapping must be a credential-free HTTP(S) repository URL.".into())); }
        let location = parse_remote_url(mapping).ok_or_else(|| crate::ForgeError::Input("Invalid forge mapping URL.".into()))?;
        crate::lookup::require_host(ForgeKind::Gitlab, &location.host)?;
        return identity_from_location(remote, location, None, Some(mapping), provider, origins).map(Some);
    }
    let Some((location, original_host)) = crate::origins::resolve_identity_location(runner, dir, url).await? else { return Ok(None); };
    let web_url = (url.starts_with("http://") || url.starts_with("https://"))
        .then(|| format!("{}://{}/{}", if url.starts_with("http://") { "http" } else { "https" }, location.host, location.path));
    identity_from_location(remote, location, original_host.as_deref(), web_url.as_deref(), provider, origins).map(Some)
}

pub(crate) fn web_scheme(identity: &RepositoryIdentity) -> Option<&str> {
    identity.web_url.as_deref().and_then(|url| url.split_once("://").map(|(scheme, _)| scheme))
}

pub(crate) fn compatible_web_schemes(left: &RepositoryIdentity, right: &RepositoryIdentity) -> bool {
    match (web_scheme(left), web_scheme(right)) {
        (Some(left), Some(right)) => left.eq_ignore_ascii_case(right),
        _ => true,
    }
}

/// Every live fetch identity and push destination, in `git remote -v` order.
/// Push destinations that conflict with their forge mapping are omitted.
pub async fn remote_identities(
    runner: &dyn Runner, dir: &str, origins: &[ForgeOrigin],
) -> Result<(Vec<RepositoryIdentity>, Vec<RepositoryIdentity>), crate::ForgeError> {
    let (fetches, pushes, _, _) = local_remotes(runner, dir, origins).await?;
    Ok((fetches, pushes))
}

/// Resolves the explicitly selected fetch or push destination without choosing a branch.
pub async fn identity_for_remote(
    runner: &dyn Runner, dir: &str, remote: &str, push: bool, origins: &[ForgeOrigin],
) -> Result<RepositoryIdentity, crate::ForgeError> {
    let (fetches, pushes, rejected, _) = local_remotes(runner, dir, origins).await?;
    if push && rejected.iter().any(|name| name == remote) {
        return Err(crate::ForgeError::Input("The selected push destination conflicts with its forge mapping.".into()));
    }
    let mut matches = (if push { pushes } else { fetches }).into_iter().filter(|identity| identity.remote == remote);
    let identity = matches.next().ok_or_else(|| crate::ForgeError::Input("The selected remote has no supported repository destination.".into()))?;
    if matches.next().is_some() {
        return Err(crate::ForgeError::Input("The selected remote has more than one repository destination.".into()));
    }
    Ok(identity)
}

/// Live fetch identities, plus the distinct push identities. Explicit mappings
/// use local `noli.remote.<name>.provider` and `.webUrl` (full repository URL).
async fn local_remotes(runner: &dyn Runner, dir: &str, origins: &[ForgeOrigin]) -> Result<(Vec<RepositoryIdentity>, Vec<RepositoryIdentity>, Vec<String>, GitConfig), crate::ForgeError> {
    let out = crate::lookup::run_ok(runner, Cmd::git(["remote", "-v"]).cwd(dir)).await?;
    let text = out.stdout_text();
    let names: std::collections::BTreeSet<_> = text.lines().filter_map(|line| {
        let mut fields = line.split_whitespace();
        let name = fields.next()?;
        fields.next()?;
        fields.next()?;
        Some(name)
    }).collect();
    let mut keys = Vec::with_capacity(1 + names.len() * 2);
    keys.push("noli.reviewremote".into());
    for name in names {
        keys.push(format!("noli.remote.{name}.weburl"));
        keys.push(format!("noli.remote.{name}.provider"));
    }
    let config = GitConfig::read(runner, dir, true, &keys).await?;
    let mut fetch = Vec::new();
    let mut push = Vec::new();
    let mut rejected_pushes = Vec::new();
    for line in text.lines() {
        let fields: Vec<_> = line.split_whitespace().collect();
        let [name, url, direction] = fields.as_slice() else { continue; };
        let mapped = mapped_identity_with_config(runner, dir, name, url, origins, &config).await;
        let mut identity = match mapped {
            Ok(Some(identity)) => identity,
            Ok(None) | Err(_) if *direction == "(push)" => { rejected_pushes.push((*name).to_owned()); continue; }
            Ok(None) => continue,
            Err(error) => return Err(error),
        };
        if *direction == "(push)" {
            let fetch_url = text.lines().find_map(|line| {
                let fields: Vec<_> = line.split_whitespace().collect();
                match fields.as_slice() { [fetch_name, fetch_url, "(fetch)"] if fetch_name == name => Some(*fetch_url), _ => None }
            });
            if fetch_url != Some(*url) {
                let push_location = match crate::origins::resolve_remote_location(runner, dir, url).await {
                    Ok(Some(location)) => location,
                    _ => { rejected_pushes.push((*name).to_owned()); continue; }
                };
                if url.starts_with("http://") || url.starts_with("https://") {
                    let push_protocol = if url.starts_with("http://") { "http" } else { "https" };
                    let canonical_protocol = if identity.web_url.as_deref().is_some_and(|url| url.starts_with("http://")) { "http" } else { "https" };
                    if push_location.host != identity.host || push_protocol != canonical_protocol {
                        rejected_pushes.push((*name).to_owned());
                        continue;
                    }
                }
                let fetch_location = match fetch_url {
                    Some(url) => match crate::origins::resolve_remote_location(runner, dir, url).await {
                        Ok(location) => location,
                        Err(_) => { rejected_pushes.push((*name).to_owned()); continue; }
                    },
                    None => None,
                };
                let same_alias = fetch_location.as_ref().is_some_and(|fetch| fetch.host == push_location.host);
                let canonical_host = strip_port(&identity.host).trim_matches(['[', ']']);
                let push_host = strip_port(&push_location.host).trim_matches(['[', ']']);
                if !same_alias && !canonical_host.eq_ignore_ascii_case(push_host) {
                    rejected_pushes.push((*name).to_owned());
                    continue;
                }
                let logical_host = identity.key.split_once('/').map_or(identity.host.as_str(), |(host, _)| host);
                identity.key = format!("{logical_host}/{}", push_location.path).to_lowercase();
                identity.path = if let Some(origin) = identity.origin.as_ref()
                    && (url.starts_with("http://") || url.starts_with("https://")) {
                    let Some(origin) = origins.iter().find(|configured| configured.id == *origin)
                        .cloned().or_else(|| crate::origins::origin_for_url(url, identity.forge, origins).ok().flatten()) else {
                        rejected_pushes.push((*name).to_owned()); continue;
                    };
                    match crate::origins::repository_path(&origin, url) {
                        Ok(path) => path,
                        Err(_) => { rejected_pushes.push((*name).to_owned()); continue; }
                    }
                } else { push_location.path };
                identity.stable = None;
                identity.web_url = identity.origin.as_ref().map(|origin| format!("{}/{}", origin.0, identity.path));

            }
        }
        let entries = if *direction == "(push)" { &mut push } else { &mut fetch };
        if !entries.iter().any(|r: &RepositoryIdentity| r.remote == *name && r.same_repository(&identity) && web_scheme(r) == web_scheme(&identity)) { entries.push(identity); }
    }
    Ok((fetch, push, rejected_pushes, config))
}

/// Observational local discovery: never fetches, authenticates or changes Git.
pub async fn review_context(runner: &dyn Runner, dir: &str, branch: &str, origins: &[ForgeOrigin]) -> Result<ReviewContext, crate::ForgeError> {
    review_context_for_target(runner, dir, branch, origins, None).await
}

pub async fn review_context_for_target(runner: &dyn Runner, dir: &str, branch: &str, origins: &[ForgeOrigin], target_remote: Option<&str>) -> Result<ReviewContext, crate::ForgeError> {
    review_context_for_remotes(runner, dir, branch, origins, target_remote, None).await
}

pub async fn review_context_for_remotes(runner: &dyn Runner, dir: &str, branch: &str, origins: &[ForgeOrigin], target_remote: Option<&str>, head_remote: Option<&str>) -> Result<ReviewContext, crate::ForgeError> {
    // Read each configuration scope once, not once per key or remote direction.
    // The native caller still fences this fresh observation with context keys.
    let keys = [format!("branch.{branch}.remote"), format!("branch.{branch}.merge"),
        format!("branch.{branch}.pushremote"), "remote.pushdefault".into()];
    let ((remotes, pushes, rejected_pushes, local), effective) = tokio::try_join!(
        local_remotes(runner, dir, origins),
        GitConfig::read(runner, dir, false, &keys),
    )?;
    let tracking = effective.get(&format!("branch.{branch}.remote"));
    let merge = effective.get(&format!("branch.{branch}.merge"));
    let explicit = target_remote.or_else(|| local.get("noli.reviewremote"));
    let publish = effective.get(&format!("branch.{branch}.pushremote")).or_else(|| effective.get("remote.pushdefault"));
    let select = |name: &str| -> Result<RepositoryIdentity, crate::ForgeError> {
        remotes.iter().find(|r| r.remote == name).cloned()
            .ok_or_else(|| crate::ForgeError::Input(format!("Remote {name} has no usable repository identity.")))
    };
    let target = if let Some(name) = explicit.as_deref() { select(name)? }
        else if remotes.iter().any(|r| r.remote == "upstream") { select("upstream")? }
        else if let Some(name) = tracking.as_deref().filter(|r| *r != ".") { select(name)? }
        else {
            let first = remotes.first().ok_or_else(|| crate::ForgeError::Input("No repository remote is configured.".into()))?;
            if remotes.iter().any(|r| !r.same_repository(first)) {
                return Err(crate::ForgeError::Input("Several review repositories are possible. Choose a target remote.".into()));
            }
            first.clone()
        };
    let branch_ref = format!("refs/heads/{branch}");
    let tracking_head = tracking.as_deref().filter(|r| *r != "." && merge.as_deref() == Some(branch_ref.as_str()));
    let head_remote = head_remote.or(publish.as_deref()).or(tracking_head)
        .or_else(|| remotes.iter().find(|r| r.remote == "origin").map(|r| r.remote.as_str()))
        .unwrap_or(&target.remote);
    if rejected_pushes.iter().any(|name| name == head_remote) {
        return Err(crate::ForgeError::Input(format!("Remote {head_remote} has an incompatible or unidentified push destination. Choose an explicit compatible publish remote.")));
    }
    let destinations: Vec<_> = pushes.iter().filter(|r| r.remote == head_remote).collect();
    if destinations.iter().any(|r| !r.same_repository(destinations[0]) || web_scheme(r) != web_scheme(destinations[0])) {
        return Err(crate::ForgeError::Input("The publish remote has multiple repository destinations.".into()));
    }
    let head_remote = head_remote.to_owned();
    let head = match destinations.first() { Some(identity) => (*identity).clone(), None => select(&head_remote)? };
    if head.host != target.host || head.origin != target.origin || head.forge != target.forge || !compatible_web_schemes(&head, &target) {
        return Err(crate::ForgeError::Input("Review head and target must use the same provider host. Choose an explicit compatible destination.".into()));
    }
    let reference = format!("refs/remotes/{}/HEAD", target.remote);
    let out = crate::lookup::run(runner, Cmd::git(["symbolic-ref", "--quiet", "--short", &reference]).cwd(dir)).await?;
    let default = out.success().then(|| out.stdout_text().trim().to_owned())
        .and_then(|name| name.strip_prefix(&format!("{}/", target.remote)).map(str::to_owned));
    let target_branch = default.or_else(|| if tracking.as_deref() == Some(target.remote.as_str()) {
        merge.as_deref().map(|b| b.trim_start_matches("refs/heads/").to_owned()).filter(|b| b != branch)
    } else { None });
    Ok(ReviewContext { head, target, branch: branch.into(), target_branch, publish_remote: Some(head_remote.to_owned()), candidates: remotes })
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {

    use super::*;

    /// Each initial probe must start while the others are held. Serializing
    /// any of them deadlocks until the unchanged foreground budget expires.
    #[tokio::test(flavor = "current_thread")]
    async fn review_context_overlaps_independent_local_probes() {
        struct GatedRunner {
            context: tokio::sync::Barrier,
        }
        #[async_trait::async_trait]
        impl Runner for GatedRunner {
            async fn run(&self, command: Cmd) -> Result<crate::runner::CmdOutput, crate::runner::RunError> {
                assert_eq!(command.program, "git");
                let args: Vec<_> = command.args.iter().map(String::as_str).collect();
                let (code, text) = match args.as_slice() {
                    ["remote", "-v"] => {
                        self.context.wait().await;
                        (0, "origin\thttps://github.com/owner/repo.git (fetch)\norigin\thttps://github.com/owner/repo.git (push)\n")
                    },
                    ["config", "--local", "--null", "--get-regexp", _] => {
                        (0, "noli.remote.origin.provider\ngithub\0")
                    },
                    ["config", "--null", "--get-regexp", _] => {
                        self.context.wait().await;
                        (0, "branch.topic.remote\norigin\0branch.topic.merge\nrefs/heads/topic\0")
                    },
                    ["symbolic-ref", "--quiet", "--short", "refs/remotes/origin/HEAD"] => (0, "origin/main\n"),
                    _ => return Err(crate::runner::RunError(format!("unexpected command: {command:?}"))),
                };
                Ok(crate::runner::CmdOutput { code: Some(code), stdout: text.as_bytes().to_vec(), ..Default::default() })
            }
        }
        let runner = GatedRunner { context: tokio::sync::Barrier::new(2) };
        let context = tokio::time::timeout(std::time::Duration::from_millis(250),
            review_context_for_remotes(&runner, "/checkout", "topic", &[], None, None)).await
            .expect("independent local probes must overlap, not consume a serial foreground budget").unwrap();
        assert_eq!(context.target.remote, "origin");
        assert_eq!(context.head.path, "owner/repo");
        assert_eq!(context.target_branch.as_deref(), Some("main"));
    }

    #[test]
    fn configuration_snapshot_preserves_last_value_empty_overrides_and_subsection_case() {
        let config = GitConfig::parse("branch.Topic.remote\nfirst\0branch.Topic.remote\nlast\0branch.topic.remote\nlower\0noli.reviewremote\nold\0noli.reviewremote\n \0noli.remote.origin.weburl\nhttps://example.test/a\nb\0noli.flag\0");
        assert_eq!(config.get("branch.Topic.remote"), Some("last"));
        assert_eq!(config.get("branch.topic.remote"), Some("lower"));
        assert_eq!(config.get("noli.reviewremote"), None);
        assert_eq!(config.get("noli.remote.origin.weburl"), Some("https://example.test/a\nb"));
        assert_eq!(config.get("noli.flag"), None);
    }

    fn key(url: &str) -> Option<String> {
        parse_remote_url(url).map(|l| l.key())
    }

    #[test]
    fn normalises_every_remote_spelling_to_one_key() {
        let cases = [
            (
                "git@github.com:ExampleOrg/noli.git",
                "github.com/exampleorg/noli",
            ),
            (
                "https://github.com/ExampleOrg/noli",
                "github.com/exampleorg/noli",
            ),
            (
                "https://user:secret@GitHub.com/ExampleOrg/noli.git/",
                "github.com/exampleorg/noli",
            ),
            (
                "ssh://git@github.com/ExampleOrg/noli.git",
                "github.com/exampleorg/noli",
            ),
            (
                "git://github.com/ExampleOrg/noli.git",
                "github.com/exampleorg/noli",
            ),
            (
                "ssh://git@git.example.com:2222/ExampleOrg/ansible.git",
                "git.example.com/exampleorg/ansible",
            ),
            (
                "https://git.example.com:8443/group/sub/deeper/project.git",
                "git.example.com:8443/group/sub/deeper/project",
            ),
            (
                "git@gitlab.sage.edu:its/infra/tools.git",
                "gitlab.sage.edu/its/infra/tools",
            ),
            ("https://[::1]:3000/a/b.git", "[::1]:3000/a/b"),
        ];
        for (url, want) in cases {
            assert_eq!(key(url).as_deref(), Some(want), "{url}");
        }
    }

    #[test]
    fn rejects_local_paths_and_unknown_schemes() {
        for url in [
            "/srv/git/repo.git",
            "./repo",
            "file:///srv/repo.git",
            "C/x:y",
            "host:",
            "",
        ] {
            assert_eq!(key(url), None, "{url}");
        }
    }

    #[test]
    fn keeps_path_case_for_provider_calls() {
        let l = parse_remote_url("git@github.com:ExampleOrg/omp-noli.git").unwrap();
        assert_eq!(l.host, "github.com");
        assert_eq!(l.path, "ExampleOrg/omp-noli");
    }

    #[test]
    fn self_hosted_gitlab_requires_an_explicit_origin_for_that_exact_host() {
        let origins = [crate::origins::default_origin(ForgeKind::Gitlab, "https://git.example.com").unwrap()];
        assert_eq!(classify_host("git.example.com", &origins), Some(ForgeKind::Gitlab));
        assert_eq!(classify_host("Git.Example.Com", &origins), Some(ForgeKind::Gitlab));
        assert_eq!(classify_host("example.com", &origins), None);
        assert_eq!(classify_host("gitlab.sage.edu", &origins), None);
        assert_eq!(classify_host("gitlab.com", &[]), Some(ForgeKind::Gitlab));
    }

    #[test]
    fn prefers_upstream_then_origin_then_first() {
        let both = "fork\tgit@github.com:me/x.git (fetch)\nfork\tgit@github.com:me/x.git (push)\n\
                    origin\tgit@github.com:o/x.git (fetch)\nupstream\tgit@github.com:u/x.git (fetch)\n";
        assert_eq!(pick_remote(both).unwrap().0, "upstream");
        let origin = "a\thttps://h/a.git (fetch)\norigin\thttps://h/o.git (fetch)\n";
        assert_eq!(pick_remote(origin).unwrap().0, "origin");
        let other = "zeta\thttps://h/z.git (fetch)\nzeta\thttps://h/z.git (push)\n";
        assert_eq!(
            pick_remote(other).unwrap(),
            ("zeta".into(), "https://h/z.git".into())
        );
        assert_eq!(pick_remote(""), None);
    }
}
