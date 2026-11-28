//! Explicit API deployments and stable repository discovery through native HTTP.

use std::collections::BTreeMap;
use std::time::{SystemTime, UNIX_EPOCH};

use noli_ui_api::{
    ForgeCapabilityState, ForgeKind, ForgeOrigin, ForgeOriginId, ForgeOriginProbe,
    ForgeRepository, ForgeRepositoryRef, StableRepositoryId,
};
use reqwest::Url;
use serde_json::Value;
use tokio_util::sync::CancellationToken;

use crate::transport::{ApiRequest, ForgeRequester};
use crate::{Cmd, ForgeError, Runner};

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RepositorySelector {
    Path(String),
    Stable(StableRepositoryId),
}

/// A fork observation includes its parent separately; it never selects a review target.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ResolvedRepository {
    pub repository: ForgeRepository,
    pub upstream: Option<ForgeRepository>,
}

fn input(message: &str) -> ForgeError {
    ForgeError::Input(message.into())
}

fn base_url(value: &str) -> Result<Url, ForgeError> {
    if value.chars().any(char::is_whitespace) || value.contains('\\') {
        return Err(input("Forge origin must be a credential-free absolute HTTP(S) URL."));
    }
    let url = Url::parse(value).map_err(|_| input("Invalid forge origin URL."))?;
    if !matches!(url.scheme(), "https" | "http") || url.host_str().is_none()
        || !url.username().is_empty() || url.password().is_some()
        || url.query().is_some() || url.fragment().is_some()
    {
        return Err(input("Forge origin must be a credential-free absolute HTTP(S) URL."));
    }
    // Reject spellings whose normalization could change a configured boundary.
    let path = value.split_once("://").and_then(|(_, rest)| rest.split_once('/')).map_or("", |(_, path)| path);
    if path.split('/').any(|part| matches!(part, "." | "..") || part.contains('%')) {
        return Err(input("Forge origin paths cannot contain relative or encoded segments."));
    }
    Ok(url)
}

fn canonical_base(value: &str) -> Result<String, ForgeError> {
    let url = base_url(value)?;
    Ok(url.as_str().trim_end_matches('/').to_owned())
}

/// Only explicit provider configuration or exact known public hosts establish a provider.
pub fn default_origin(provider: ForgeKind, web_base: &str) -> Result<ForgeOrigin, ForgeError> {
    let web_base = canonical_base(web_base)?;
    let (rest_base, graphql_base) = match provider {
        ForgeKind::Github if web_base == "https://github.com" => (
            "https://api.github.com".into(), "https://api.github.com/graphql".into(),
        ),
        ForgeKind::Github => (format!("{web_base}/api/v3"), format!("{web_base}/api/graphql")),
        ForgeKind::Gitlab => (format!("{web_base}/api/v4"), format!("{web_base}/api/graphql")),
    };
    Ok(ForgeOrigin { artifact_registry_base: None, id: ForgeOriginId(web_base.clone()), provider, web_base, rest_base,
    graphql_base: Some(graphql_base), ca_policy: None, revision: 1, })
}

pub fn validate_origin(origin: &ForgeOrigin) -> Result<(), ForgeError> {
    if origin.revision == 0 || origin.revision > i64::MAX as u64 {
        return Err(input("Forge origin revision must be a positive SQLite integer."));
    }
    if canonical_base(&origin.web_base)? != origin.web_base || origin.id.0 != origin.web_base {
        return Err(input("Forge origin ID must equal its canonical web deployment base."));
    }
    for endpoint in std::iter::once(&origin.rest_base).chain(origin.graphql_base.iter()) {
        if canonical_base(endpoint)? != *endpoint {
            return Err(input("Forge API bases must use canonical absolute URLs."));
        }
    }
    if origin.ca_policy.as_ref().is_some_and(|policy| policy.0.is_empty()) {
        return Err(input("Forge CA policy reference must not be empty."));
    }
    if let Some(registry) = &origin.artifact_registry_base {
        if origin.provider != ForgeKind::Gitlab || !registry.starts_with("https://") || canonical_base(registry)? != *registry {
            return Err(input("Artifact Registry requires a canonical credential-free HTTPS npm endpoint on a GitLab origin."));
        }
    }
    Ok(())
}

/// Matches a web URL to a registered deployment, preferring the longest path prefix.
/// SSH ports have already been discarded by the caller, never copied into this URL.
pub fn origin_for_url(
    web_url: &str, provider: Option<ForgeKind>, origins: &[ForgeOrigin],
) -> Result<Option<ForgeOrigin>, ForgeError> {
    let url = base_url(web_url)?;
    if let Some(origin) = origins.iter().filter(|origin| {
        provider.is_none_or(|provider| provider == origin.provider)
            && within_base(&origin.web_base, &url)
    }).max_by_key(|origin| origin.web_base.len()) {
        validate_origin(origin)?;
        return Ok(Some(origin.clone()));
    }
    let known = match url.host_str() {
        Some("github.com") if url.port().is_none() => Some(ForgeKind::Github),
        Some("gitlab.com") if url.port().is_none() => Some(ForgeKind::Gitlab),
        _ => None,
    };
    let Some(provider) = provider.or(known) else { return Ok(None); };
    let base = format!("{}://{}", url.scheme(), url.authority());
    default_origin(provider, &base).map(Some)
}

/// SSH authority supplies no web port or deployment prefix. Only an unambiguous
/// configured deployment or an exact public hostname can supply those facts.
pub fn origin_for_ssh_host(host: &str, origins: &[ForgeOrigin]) -> Result<Option<ForgeOrigin>, ForgeError> {
    let mut matching = origins.iter().filter(|origin| {
        Url::parse(&origin.web_base).is_ok_and(|url| url.host_str().is_some_and(|configured|
            configured.trim_matches(['[', ']']).eq_ignore_ascii_case(host.trim_matches(['[', ']']))))
    });
    if let Some(origin) = matching.next() {
        if matching.next().is_some() {
            return Err(input("Several forge deployments use this SSH host. Configure an explicit remote web URL."));
        }
        validate_origin(origin)?;
        return Ok(Some(origin.clone()));
    }
    if host.eq_ignore_ascii_case("github.com") {
        default_origin(ForgeKind::Github, "https://github.com").map(Some)
    } else if host.eq_ignore_ascii_case("gitlab.com") {
        default_origin(ForgeKind::Gitlab, "https://gitlab.com").map(Some)
    } else { Ok(None) }
}

fn within_base(base: &str, url: &Url) -> bool {
    let Ok(base) = Url::parse(base) else { return false; };
    if base.origin() != url.origin() { return false; }
    let prefix = base.path().trim_end_matches('/');
    url.path() == prefix || url.path().strip_prefix(prefix).is_some_and(|rest| rest.starts_with('/'))
}

pub fn repository_path(origin: &ForgeOrigin, web_url: &str) -> Result<String, ForgeError> {
    let url = base_url(web_url)?;
    if !within_base(&origin.web_base, &url) {
        return Err(input("Repository URL is outside the configured forge deployment."));
    }
    let base = base_url(&origin.web_base)?;
    let path = url.path().strip_prefix(base.path().trim_end_matches('/')).unwrap_or("").trim_matches('/');
    let path = path.strip_suffix(".git").unwrap_or(path);
    validate_path(path)?;
    Ok(path.into())
}

pub(crate) fn validate_path(path: &str) -> Result<(), ForgeError> {
    if !path.contains('/') || path.chars().any(char::is_control)
        || path.split('/').any(|part| part.is_empty() || matches!(part, "." | ".."))
        || path.contains(['?', '#', '\\', '%'])
    {
        return Err(input("Invalid repository path."));
    }
    Ok(())
}

/// Resolves only SSH forms using the owning machine's effective SSH configuration.
/// `ssh -G` can execute locally configured Match exec commands; no configuration is logged.
pub async fn resolve_remote_location(
    runner: &dyn Runner, dir: &str, remote_url: &str,
) -> Result<Option<crate::RemoteLocation>, ForgeError> {
    Ok(resolve_remote_context(runner, dir, remote_url).await?.map(|(location, _)| location))
}

pub(crate) async fn resolve_identity_location(
    runner: &dyn Runner, dir: &str, remote_url: &str,
) -> Result<Option<(crate::RemoteLocation, Option<String>)>, ForgeError> {
    Ok(resolve_remote_context(runner, dir, remote_url).await?
        .map(|(location, ssh)| (location, ssh.map(|configuration| configuration.original_host))))
}

struct SshConfiguration {
    original_host: String,
    // Effective configuration stays on the owning machine; retain only its digest.
    digest: [u8; 32],
}

async fn resolve_remote_context(
    runner: &dyn Runner, dir: &str, remote_url: &str,
) -> Result<Option<(crate::RemoteLocation, Option<SshConfiguration>)>, ForgeError> {
    let Some(mut location) = crate::parse_remote_url(remote_url) else { return Ok(None); };
    let mut args = vec!["-G".to_owned()];
    let host = if let Some((scheme, _)) = remote_url.split_once("://") {
        if !matches!(scheme.to_ascii_lowercase().as_str(), "ssh" | "git+ssh" | "ssh+git") {
            return Ok(Some((location, None)));
        }
        let normalized = format!("ssh://{}", remote_url.split_once("://").map_or("", |(_, rest)| rest));
        let url = Url::parse(&normalized).map_err(|_| input("Invalid SSH remote URL."))?;
        if url.password().is_some() { return Err(input("SSH remote passwords are not supported.")); }
        if !url.username().is_empty() {
            args.extend(["-l".into(), url.username().into()]);
        }
        if let Some(port) = url.port() { args.extend(["-p".into(), port.to_string()]); }
        url.host_str().ok_or_else(|| input("SSH remote has no host."))?.to_owned()
    } else {
        let authority = remote_url.split_once(':').map_or("", |(authority, _)| authority);
        if let Some((user, host)) = authority.rsplit_once('@') {
            if user.is_empty() || user.chars().any(char::is_whitespace) {
                return Err(input("Invalid SSH remote user."));
            }
            args.extend(["-l".into(), user.into()]);
            host.into()
        } else { authority.into() }
    };
    validate_ssh_host(&host)?;
    args.extend(["--".into(), host]);
    let output = runner.run(Cmd::new("ssh", args).cwd(dir)).await
        .map_err(|_| ForgeError::Failed("Unable to resolve SSH host on the owning machine.".into()))?;
    if !output.success() || output.truncated {
        return Err(ForgeError::Failed("Effective SSH host discovery failed on the owning machine.".into()));
    }
    let text = std::str::from_utf8(&output.stdout)
        .map_err(|_| ForgeError::Failed("SSH configuration output is not UTF-8.".into()))?;
    let mut hostnames = text.lines().filter_map(|line| {
        let (key, value) = line.split_once(char::is_whitespace)?;
        (key == "hostname").then_some(value.trim())
    });
    let hostname = hostnames.next().ok_or_else(|| ForgeError::Failed("SSH configuration omitted hostname.".into()))?;
    if hostnames.next().is_some() { return Err(input("SSH configuration returned multiple hostnames.")); }
    validate_ssh_host(hostname)?;
    let original_host = std::mem::replace(&mut location.host, hostname.trim_matches(['[', ']']).to_ascii_lowercase());
    use sha2::Digest;
    Ok(Some((location, Some(SshConfiguration { original_host, digest: sha2::Sha256::digest(&output.stdout).into() }))))
}

/// A memory-only digest for guarded context caches. Effective SSH configuration
/// is neither persisted nor logged; aliases are reevaluated on the owning host.
pub async fn ssh_context_fingerprint(runner: &dyn Runner, dir: &str) -> Result<[u8; 32], ForgeError> {
    use sha2::Digest;
    let output = crate::lookup::run_ok(runner, Cmd::git(["remote", "-v"]).cwd(dir)).await?;
    let text = output.stdout_text();
    let mut seen = std::collections::HashSet::new();
    let mut hash = sha2::Sha256::new();
    for line in text.lines() {
        let mut parts = line.split_whitespace();
        let (Some(_), Some(url)) = (parts.next(), parts.next()) else { continue; };
        if !seen.insert(url) { continue; }
        if let Some((_, Some(configuration))) = resolve_remote_context(runner, dir, url).await? {
            hash.update(configuration.digest);
        }
    }
    Ok(hash.finalize().into())
}

fn validate_ssh_host(host: &str) -> Result<(), ForgeError> {
    if host.is_empty() || host.starts_with('-')
        || !host.chars().all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | '_' | ':' | '[' | ']'))
    {
        return Err(input("Invalid SSH host or alias."));
    }
    Ok(())
}

fn decimal_id(value: &Value) -> Result<String, ForgeError> {
    let id = match value {
        Value::String(value) => value.clone(),
        Value::Number(value) if value.is_u64() => value.to_string(),
        _ => return Err(ForgeError::Failed("Provider returned an invalid repository ID.".into())),
    };
    validate_id(&id)?;
    Ok(id)
}

fn validate_id(id: &str) -> Result<(), ForgeError> {
    if id.is_empty() || id.starts_with('0') || !id.bytes().all(|c| c.is_ascii_digit()) {
        return Err(input("Stable repository IDs must be positive canonical decimal strings."));
    }
    Ok(())
}

fn string_field<'a>(value: &'a Value, field: &str) -> Result<&'a str, ForgeError> {
    value.get(field).and_then(Value::as_str).filter(|s| !s.is_empty())
        .ok_or_else(|| ForgeError::Failed(format!("Provider repository response omitted {field}.")))
}

fn parse_repository(origin: &ForgeOrigin, value: &Value, fetched_ms: i64) -> Result<ForgeRepository, ForgeError> {
    let (id, path, web_url) = match origin.provider {
        ForgeKind::Github => (StableRepositoryId::Github {
            repository_id: decimal_id(&value["id"])?,
            node_id: string_field(value, "node_id")?.into(),
        }, string_field(value, "full_name")?, string_field(value, "html_url")?),
        ForgeKind::Gitlab => (StableRepositoryId::Gitlab { project_id: decimal_id(&value["id"])? },
            string_field(value, "path_with_namespace")?, string_field(value, "web_url")?),
    };
    validate_path(path)?;
    if repository_path(origin, web_url)? != path {
        return Err(ForgeError::Failed("Provider repository URL and path disagree.".into()));
    }
    Ok(ForgeRepository {
        repository: ForgeRepositoryRef { origin: origin.id.clone(), id },
        path: path.into(), web_url: web_url.into(),
        default_branch: value.get("default_branch").and_then(Value::as_str).map(str::to_owned),
        upstream: None, fetched_ms,
    })
}

pub fn parse_repository_response(
    origin: &ForgeOrigin, selector: &RepositorySelector, value: &Value, fetched_ms: i64,
) -> Result<ResolvedRepository, ForgeError> {
    validate_origin(origin)?;
    let mut repository = parse_repository(origin, value, fetched_ms)?;
    match selector {
        RepositorySelector::Stable(id) if id != &repository.repository.id => {
            return Err(ForgeError::Conflict("Provider returned a different stable repository identity.".into()));
        }
        RepositorySelector::Path(path) if !path.eq_ignore_ascii_case(&repository.path) => {
            return Err(ForgeError::Conflict("Provider returned a different repository path during first resolution.".into()));
        }
        _ => {}
    }
    let upstream_value = match origin.provider {
        ForgeKind::Github => value.get("parent"),
        ForgeKind::Gitlab => value.get("forked_from_project"),
    }.filter(|value| !value.is_null());
    let upstream = upstream_value.map(|value| parse_repository(origin, value, fetched_ms)).transpose()?;
    repository.upstream = upstream.as_ref().map(|upstream| upstream.repository.clone());
    if repository.upstream.as_ref() == Some(&repository.repository) {
        return Err(ForgeError::Failed("Provider returned a repository as its own upstream.".into()));
    }
    Ok(ResolvedRepository { repository, upstream })
}

fn encoded_segment(value: &str) -> String {
    use std::fmt::Write;
    let mut encoded = String::with_capacity(value.len());
    for byte in value.bytes() {
        if byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_' | b'.' | b'~') {
            encoded.push(char::from(byte));
        } else {
            // Writing to String is infallible.
            let _ = write!(encoded, "%{byte:02X}");
        }
    }
    encoded
}

pub fn repository_endpoint(provider: ForgeKind, selector: &RepositorySelector) -> Result<String, ForgeError> {
    match selector {
        RepositorySelector::Path(path) => {
            validate_path(path)?;
            match provider {
                ForgeKind::Gitlab => Ok(format!("projects/{}", encoded_segment(path))),
                ForgeKind::Github => {
                    let (owner, repo) = path.split_once('/').filter(|(_, repo)| !repo.contains('/'))
                        .ok_or_else(|| input("GitHub repository paths must contain owner and repository."))?;
                    Ok(format!("repos/{}/{}", encoded_segment(owner), encoded_segment(repo)))
                }
            }
        }
        RepositorySelector::Stable(id) => {
            if id.provider() != provider { return Err(input("Stable repository provider does not match the origin.")); }
            validate_id(id.provider_id())?;
            Ok(format!("{}/{}", match provider {
                ForgeKind::Github => "repositories", ForgeKind::Gitlab => "projects",
            }, id.provider_id()))
        }
    }
}

fn now_ms() -> Result<i64, ForgeError> {
    let elapsed = SystemTime::now().duration_since(UNIX_EPOCH)
        .map_err(|_| ForgeError::Failed("System clock predates the Unix epoch.".into()))?;
    i64::try_from(elapsed.as_millis()).map_err(|_| ForgeError::Failed("System clock is out of range.".into()))
}

pub async fn resolve_repository(
    client: &(impl ForgeRequester + ?Sized), selector: RepositorySelector, cancel: &CancellationToken,
) -> Result<ResolvedRepository, ForgeError> {
    let origin = client.origin();
    let endpoint = repository_endpoint(origin.provider, &selector)?;
    let fetched_ms = now_ms()?;
    let response = client.request(ApiRequest::get(endpoint), cancel).await?;
    parse_repository_response(origin, &selector, &response.json::<Value>()?, fetched_ms)
}

/// Only explicit Community Edition metadata proves Premium merge features cannot be configured.
pub(crate) async fn gitlab_community_edition(client: &(impl ForgeRequester + ?Sized), cancel: &CancellationToken) -> Result<bool, ForgeError> {
    let response = client.request(ApiRequest::get("metadata"), cancel).await?;
    if response.status != 200 || response.truncation.is_some() {
        return Err(ForgeError::Failed("GitLab edition evidence is incomplete.".into()));
    }
    Ok(response.json::<Value>()?["enterprise"].as_bool() == Some(false))
}

/// Whether this machine can hold an HTTP exchange with the deployment's API now.
/// Unauthenticated, so it never spends a credential: GitHub serves `meta`, and
/// GitLab answers `version` with 401. Any response short of a server or gateway
/// failure proves the path, TLS trust included; nothing else is concluded.
pub async fn reachable(client: &(impl ForgeRequester + ?Sized), cancel: &CancellationToken) -> Result<(), ForgeError> {
    let endpoint = match client.origin().provider { ForgeKind::Github => "meta", ForgeKind::Gitlab => "version" };
    match client.request(ApiRequest::get(endpoint), cancel).await {
        Ok(_) | Err(ForgeError::Auth(_) | ForgeError::PermissionDenied(_) | ForgeError::NotFound(_)
            | ForgeError::Unsupported(_) | ForgeError::Input(_) | ForgeError::Conflict(_)) => Ok(()),
        Err(error) => Err(error),
    }
}

/// Probes deployment facts only. Successful metadata does not prove account permissions.
pub async fn probe_origin(client: &(impl ForgeRequester + ?Sized), cancel: &CancellationToken) -> Result<ForgeOriginProbe, ForgeError> {
    let origin = client.origin();
    let mut probe = ForgeOriginProbe {
        origin: origin.id.clone(), checked_ms: now_ms()?, version: None, api_version: None,
        capabilities: BTreeMap::new(), limitations: Vec::new(),
    };
    let endpoints: &[&str] = match origin.provider {
        ForgeKind::Github => &["meta"], ForgeKind::Gitlab => &["version", "metadata"],
    };
    for endpoint in endpoints {
        match client.request(ApiRequest::get(*endpoint), cancel).await {
            Ok(response) => {
                let value = response.json::<Value>()?;
                if !value.is_object() {
                    return Err(ForgeError::Failed("Forge metadata response was not an object.".into()));
                }
                let version = match origin.provider {
                    ForgeKind::Github => value.get("installed_version"),
                    ForgeKind::Gitlab => value.get("version"),
                }.and_then(Value::as_str).filter(|version| !version.trim().is_empty());
                if let Some(version) = version { probe.version = Some(version.into()); }
                if origin.provider == ForgeKind::Gitlab && version.is_none() {
                    let reason = "Deployment metadata did not include a version.";
                    probe.limitations.push(reason.into());
                    probe.capabilities.insert((*endpoint).into(), ForgeCapabilityState::Unknown { reason: reason.into() });
                    continue;
                }
                if origin.provider == ForgeKind::Github {
                    probe.api_version = response.headers.get("x-github-api-version-selected")
                        .and_then(|v| v.to_str().ok()).map(str::to_owned);
                    if probe.api_version.is_none() {
                        probe.limitations.push("GitHub did not report its selected API version; requests pin 2022-11-28.".into());
                    }
                } else { probe.api_version = Some("v4".into()); }
                probe.capabilities.insert((*endpoint).into(), ForgeCapabilityState::Supported);
            }
            Err(ForgeError::Cancelled(reason)) => return Err(ForgeError::Cancelled(reason)),
            Err(ForgeError::Unsupported(_)) => {
                probe.capabilities.insert((*endpoint).into(), ForgeCapabilityState::Unsupported {
                    reason: "Deployment does not expose this metadata endpoint.".into(),
                });
            }
            Err(error) => {
                let reason = match error {
                    ForgeError::Auth(_) | ForgeError::PermissionDenied(_) => "Metadata requires an authorized account; deployment capability is unknown.",
                    ForgeError::NotFound(_) => "Metadata endpoint is unavailable or hidden from this actor; deployment capability is unknown.",
                    ForgeError::RateLimited { .. } => "Metadata probe was rate limited.",
                    _ => "Metadata probe failed; deployment capability is unknown.",
                };
                probe.limitations.push(reason.into());
                probe.capabilities.insert((*endpoint).into(), ForgeCapabilityState::Unknown { reason: reason.into() });
            }
        }
    }
    probe.capabilities.insert("graphql".into(), match origin.graphql_base {
        Some(_) => ForgeCapabilityState::Unknown { reason: "A configured endpoint does not prove GraphQL or Projects access; an account-scoped probe is required.".into() },
        None => ForgeCapabilityState::Unsupported { reason: "No GraphQL endpoint is configured.".into() },
    });
    Ok(probe)
}
