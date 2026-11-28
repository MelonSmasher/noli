//! Upstream release discovery and bounded downloads without GitHub REST quota.
//! Checks resolve the stable release redirect only. Explicit installation
//! resolves exact checksums, SDK integrity and bridge commits over HTTPS.
#[cfg(test)]
use std::borrow::Cow;
use reqwest::{Client, Response, StatusCode, Url};

#[cfg(test)]
pub(crate) type PinText = Cow<'static, str>;

/// Offline release metadata used only by test fixtures.
#[cfg(test)]
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Pins {
    /// The OMP release version; its GitHub tag is `v<version>`.
    pub(crate) omp_version: PinText,
    /// `(asset, SHA-256)` of every official executable Noli selects, copied
    /// from the release's `SHA256SUMS.txt`.
    pub(crate) omp_assets: Cow<'static, [(PinText, PinText)]>,
    /// The npm `dist.integrity` of `@oh-my-pi/pi-coding-agent@<omp_version>`.
    pub(crate) omp_sdk_integrity: PinText,
    /// The omp-noli release tag and the commit it names.
    pub(crate) bridge_tag: PinText,
    pub(crate) bridge_commit: PinText,
}

#[cfg(test)]
const fn pin(text: &'static str) -> PinText { Cow::Borrowed(text) }

/// Historical release metadata for offline tests, never a production policy.
#[cfg(test)]
pub(crate) const FIXTURE_RELEASE: Pins = Pins {
    omp_version: pin("18.13.3"),
    omp_assets: Cow::Borrowed(OMP_ASSETS),
    omp_sdk_integrity: pin(
        "sha512-FdFC0spf+AQKgYI54Kkkvo7yVhfYKx+iNLf8aWg1h0FZbkwqoy4mBAUrZK8YOC4+opXtXt5qkR2tqF8I/eAJjQ==",
    ),
    // Bridge release identity used by unit-test fixtures.
    bridge_tag: pin("v0.1.0"),
    bridge_commit: pin("1899aabc7bec862549aae8d0678393a2b19cfc1f"),
};
#[cfg(test)]
const OMP_ASSETS: &[(PinText, PinText)] = &[
    (pin("omp-darwin-arm64"), pin("b449d0d0d779a0b2e655f0ce41d5c414a253de71c67b3affc30a6528fc967314")),
    (pin("omp-darwin-x64"), pin("cfd47dc46d028bbdfc220ccb1fdd40af7a82a4e182cb3c2fd1d66a8c20d90326")),
    (pin("omp-linux-arm64"), pin("981f08df6c6344356b31aa696fdd810b8b5fa8c8851ba926d3940e793d47cc3a")),
    (pin("omp-linux-musl-arm64"), pin("be6b40ed1e99338b5e76de0800d3d9b39bb6cbfaeee28260fa9cf6fbf67cca6a")),
    (pin("omp-linux-musl-x64"), pin("70adef53b7698efd32f03f106939b0ee07190073159b6cf4de41539940e44584")),
    (pin("omp-linux-x64"), pin("42d39fa8996fed9f999e26306e60e2fdbea0c0de0d0b2d68feba275f44c41d04")),
    (pin("omp-windows-arm64.exe"), pin("0dd718446dbe6808f61a2043516b6e83a9645069fcb967c8ad8b07dc4d4f4963")),
    (pin("omp-windows-x64.exe"), pin("ce97a82dc767f4cf5683ad17e08f095a27de9a15208dc702668cce24feb1b4fb")),
];

/// A failed release request. `retry_at_ms` is set only when the service
/// rate-limited the request, so preparation can wait for it and retry.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct ReleaseError {
    pub(crate) message: String,
    pub(crate) retry_at_ms: Option<i64>,
}
impl From<String> for ReleaseError {
    fn from(message: String) -> Self { Self { message, retry_at_ms: None } }
}
impl From<&str> for ReleaseError {
    fn from(message: &str) -> Self { message.to_owned().into() }
}
impl std::fmt::Display for ReleaseError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result { f.write_str(&self.message) }
}

/// Sends release requests. Unit tests answer from replies scripted per URL,
/// which pass through the same status handling as network responses.
#[derive(Debug, Clone)]
#[cfg_attr(not(test), derive(Default))]
pub(crate) struct Releases {
    #[cfg(test)]
    scripted: Option<std::sync::Arc<parking_lot::Mutex<Scripted>>>,
}
/// Unit tests are offline unless a reply is scripted.
#[cfg(test)]
impl Default for Releases {
    fn default() -> Self {
        let releases = Self { scripted: Some(Default::default()) };
        releases.pin(FIXTURE_RELEASE);
        releases
    }
}
impl Releases {
    /// The current offline fixture, not consulted by production discovery.
    #[cfg(test)]
    pub(crate) fn pins(&self) -> Pins {
        if let Some(pins) = self.scripted.as_ref().and_then(|scripted| scripted.lock().pins.clone()) { return pins; }
        FIXTURE_RELEASE
    }
    /// Resolve only GitHub's canonical stable-release redirect. Never fetch
    /// HTML or follow a release link to another repository/host.
    pub(crate) async fn latest_stable_tag(&self, repository: &str) -> Result<String, ReleaseError> {
        let url = format!("{repository}/releases/latest");
        let client = Client::builder().https_only(true).redirect(reqwest::redirect::Policy::none())
            .connect_timeout(std::time::Duration::from_secs(15)).timeout(std::time::Duration::from_secs(30))
            .user_agent("Noli-updates").build().map_err(|_| "Cannot initialize release discovery")?;
        let response = self.get(&client, &url).await?;
        if !response.status().is_redirection() { check_status(&url, response)?; return Err("Upstream did not advertise a stable release".into()); }
        let location = response.headers().get(reqwest::header::LOCATION).and_then(|value| value.to_str().ok()).ok_or("Release redirect has no location")?;
        let base = Url::parse(repository).map_err(|_| "Invalid release repository")?;
        let target = base.join(location).map_err(|_| "Invalid release redirect")?;
        let prefix = format!("{}/releases/tag/", base.path());
        if target.origin() != base.origin() || !target.username().is_empty() || target.password().is_some() || target.query().is_some() || target.fragment().is_some() {
            return Err("Unsafe release redirect".into());
        }
        let tag = target.path().strip_prefix(&prefix).ok_or("Release redirect names another repository")?;
        let version = semver::Version::parse(tag.strip_prefix('v').unwrap_or(tag)).map_err(|_| "Invalid stable release tag")?;
        if !version.pre.is_empty() || !version.build.is_empty() { return Err("Upstream release is not stable".into()); }
        Ok(tag.to_owned())
    }
    pub(crate) async fn get(&self, client: &Client, url: &str) -> Result<Response, ReleaseError> {
        self.get_with(client, url, None).await
    }
    /// `get` with an `If-None-Match` validator (conditional refresh).
    pub(crate) async fn get_with(&self, client: &Client, url: &str, if_none_match: Option<&str>) -> Result<Response, ReleaseError> {
        let parsed = Url::parse(url).map_err(|_| "Invalid release URL")?;
        if !parsed.username().is_empty() || parsed.password().is_some() {
            return Err("Release URLs must not contain credentials".into());
        }
        #[cfg(test)]
        if let Some(scripted) = &self.scripted {
            let reply = {
                let mut scripted = scripted.lock();
                *scripted.requests.entry(url.to_owned()).or_default() += 1;
                scripted.validators.entry(url.to_owned()).or_default().push(if_none_match.map(str::to_owned));
                let queued = scripted.queued.get_mut(url).and_then(std::collections::VecDeque::pop_front);
                queued.or_else(|| scripted.replies.get(url).cloned()).ok_or("Release requests are offline in unit tests")?
            };
            use reqwest::ResponseBuilderExt;
            let mut response = axum::http::Response::builder().status(reply.status).url(parsed);
            for (name, value) in reply.headers { response = response.header(name, value); }
            return Ok(response.body(reply.body).map_err(|_| "Invalid scripted release reply")?.into());
        }
        let mut request = client.get(parsed);
        if let Some(validator) = if_none_match { request = request.header(reqwest::header::IF_NONE_MATCH, validator); }
        request.send().await.map_err(|_| format!("{} unavailable; check connectivity", source(url)).into())
    }
}

#[cfg(test)]
#[derive(Debug, Default)]
struct Scripted {
    replies: std::collections::HashMap<String, Reply>,
    /// One-shot replies served before `replies`, in order.
    queued: std::collections::HashMap<String, std::collections::VecDeque<Reply>>,
    requests: std::collections::HashMap<String, usize>,
    /// The `If-None-Match` each request sent, in order.
    validators: std::collections::HashMap<String, Vec<Option<String>>>,
    /// Exact releases advertised by the offline upstream fixtures.
    pins: Option<Pins>,
}
#[cfg(test)]
#[derive(Debug, Clone)]
pub(crate) struct Reply {
    pub(crate) status: u16,
    pub(crate) headers: Vec<(String, String)>,
    pub(crate) body: Vec<u8>,
}
#[cfg(test)]
impl Reply {
    pub(crate) fn ok(body: impl Into<Vec<u8>>) -> Self { Self { status: 200, headers: vec![], body: body.into() } }
    pub(crate) fn redirect(location: &str) -> Self { Self { status: 302, headers: vec![("location".into(), location.into())], body: vec![] } }
    pub(crate) fn status(status: u16, headers: &[(&str, &str)]) -> Self {
        Self { status, headers: headers.iter().map(|(name, value)| ((*name).into(), (*value).into())).collect(), body: vec![] }
    }
}
#[cfg(test)]
impl Releases {
    /// Real network access, for opt-in live smoke tests only.
    pub(crate) fn network() -> Self { Self { scripted: None } }
    pub(crate) fn script(&self, url: &str, reply: Reply) {
        self.scripted.as_ref().expect("scripted releases").lock().replies.insert(url.into(), reply);
    }
    /// How many requests for `url` were sent, scripted or not.
    pub(crate) fn requests(&self, url: &str) -> usize {
        self.scripted.as_ref().expect("scripted releases").lock().requests.get(url).copied().unwrap_or(0)
    }
    /// Queues a one-shot reply for `url`, served before any `script`ed one.
    pub(crate) fn push(&self, url: &str, reply: Reply) {
        self.scripted.as_ref().expect("scripted releases").lock().queued.entry(url.into()).or_default().push_back(reply);
    }
    /// The `If-None-Match` validator of every request for `url`, in order.
    pub(crate) fn validators(&self, url: &str) -> Vec<Option<String>> {
        self.scripted.as_ref().expect("scripted releases").lock().validators.get(url).cloned().unwrap_or_default()
    }
    /// Every URL requested so far, scripted or not.
    pub(crate) fn requested(&self) -> Vec<String> {
        self.scripted.as_ref().expect("scripted releases").lock().requests.keys().cloned().collect()
    }
    /// Script the upstream metadata represented by this test fixture.
    pub(crate) fn pin(&self, pins: Pins) {
        let omp = "https://github.com/can1357/oh-my-pi";
        let bridge = "https://github.com/MelonSmasher/omp-noli";
        self.script(&format!("{omp}/releases/latest"), Reply::redirect(&format!("{omp}/releases/tag/v{}", pins.omp_version)));
        self.script(&format!("{bridge}/releases/latest"), Reply::redirect(&format!("{bridge}/releases/tag/{}", pins.bridge_tag)));
        let sums: String = pins.omp_assets.iter().map(|(name, digest)| format!("{digest}  {name}\n")).collect();
        self.script(&format!("{omp}/releases/download/v{}/SHA256SUMS.txt", pins.omp_version), Reply::ok(sums));
        let metadata = serde_json::json!({"name":"@oh-my-pi/pi-coding-agent","version":pins.omp_version,"dist":{
            "tarball":format!("https://registry.npmjs.org/@oh-my-pi/pi-coding-agent/-/pi-coding-agent-{}.tgz", pins.omp_version),"integrity":pins.omp_sdk_integrity}});
        self.script(&format!("https://registry.npmjs.org/@oh-my-pi/pi-coding-agent/{}", pins.omp_version), Reply::ok(serde_json::to_vec(&metadata).unwrap()));
        crate::bridge_updates::advertise_tag(self, &pins.bridge_tag, &pins.bridge_commit);
        self.scripted.as_ref().expect("scripted releases").lock().pins = Some(pins);
    }

}

fn source(url: &str) -> &'static str {
    let parsed = Url::parse(url).ok();
    match parsed.as_ref().and_then(Url::host_str) {
        Some("github.com") => "GitHub release",
        Some("codeload.github.com") => "GitHub release archive",
        Some("registry.npmjs.org") if parsed.as_ref().is_some_and(|url| url.path().contains("/-/")) => "Official SDK archive",
        Some("registry.npmjs.org") => "npm SDK metadata",
        _ => "Release download",
    }
}

/// When a refused request may be retried, if it was rate-limited: GitHub's
/// primary limit (403/429 with `x-ratelimit-remaining: 0`) names its reset,
/// secondary limits and 429s name `retry-after`; otherwise a minute.
fn rate_limit_reset(status: StatusCode, headers: &reqwest::header::HeaderMap, now_ms: i64) -> Option<i64> {
    let number = |name: &str| headers.get(name).and_then(|value| value.to_str().ok())
        .filter(|value| !value.is_empty() && value.len() <= 20 && value.bytes().all(|byte| byte.is_ascii_digit()))
        .and_then(|value| value.parse::<i64>().ok());
    let exhausted = number("x-ratelimit-remaining") == Some(0);
    let retry_after = number("retry-after");
    if status != StatusCode::TOO_MANY_REQUESTS && !(status == StatusCode::FORBIDDEN && (exhausted || retry_after.is_some())) { return None; }
    let at = match (retry_after, number("x-ratelimit-reset")) {
        (Some(seconds), _) => now_ms.saturating_add(seconds.saturating_mul(1000)),
        (None, Some(reset)) if exhausted => reset.saturating_mul(1000),
        _ => now_ms.saturating_add(60_000),
    };
    Some(at.max(now_ms))
}

/// A UTC wall-clock time for user-facing messages.
pub(crate) fn utc(ms: i64) -> String {
    jiff::Timestamp::from_millisecond(ms).map_or_else(|_| format!("unix time {}", ms / 1000), |at| at.strftime("%Y-%m-%d %H:%M:%S UTC").to_string())
}

/// Reports the service, status and reset time only; never URL queries, bodies or headers.
pub(crate) fn check_status(url: &str, response: Response) -> Result<Response, ReleaseError> {
    let status = response.status();
    if !status.is_client_error() && !status.is_server_error() { return Ok(response); }
    let retry_at_ms = rate_limit_reset(status, response.headers(), crate::reactor::now_ms());
    let mut message = format!("{} refused (HTTP {})", source(url), status.as_u16());
    if let Some(at) = retry_at_ms { message.push_str(&format!("; rate-limited until {}", utc(at))); }
    Err(ReleaseError { message, retry_at_ms })
}

/// Reads a successful body of at most `limit` bytes.
pub(crate) async fn body(url: &str, mut response: Response, limit: usize) -> Result<Vec<u8>, ReleaseError> {
    let too_large = || format!("{} response is too large", source(url));
    if response.content_length().is_some_and(|size| size > limit as u64) { return Err(too_large().into()); }
    let mut bytes = Vec::new();
    while let Some(chunk) = response.chunk().await.map_err(|_| format!("{} response was interrupted", source(url)))? {
        if chunk.len() > limit.saturating_sub(bytes.len()) { return Err(too_large().into()); }
        bytes.extend_from_slice(&chunk);
    }
    Ok(bytes)
}

#[cfg(test)]
mod tests {
    use super::*;

    const URL: &str = "https://github.com/example/project.git/info/refs?service=git-upload-pack";

    /// Regression for #242: a scripted anonymous-quota refusal reports the
    /// reset time and carries it for the automatic retry.
    #[tokio::test]
    async fn exhausted_quota_refusal_reports_and_carries_its_reset() {
        let releases = Releases::default();
        releases.script(URL, Reply::status(403, &[("x-ratelimit-remaining", "0"), ("x-ratelimit-reset", "4102444800")]));
        let error = check_status(URL, releases.get(&Client::new(), URL).await.unwrap()).unwrap_err();
        assert_eq!(error, ReleaseError { message: "GitHub release refused (HTTP 403); rate-limited until 2100-01-01 00:00:00 UTC".into(), retry_at_ms: Some(4_102_444_800_000) });
    }
    #[tokio::test]
    async fn stable_release_discovery_tracks_upstream_and_rejects_unsafe_redirects() {
        let releases = Releases::default();
        let repository = "https://github.com/can1357/oh-my-pi";
        let url = format!("{repository}/releases/latest");
        for version in ["99.1.0", "99.2.0"] {
            releases.script(&url, Reply::redirect(&format!("{repository}/releases/tag/v{version}")));
            assert_eq!(releases.latest_stable_tag(repository).await.unwrap(), format!("v{version}"));
        }
        for location in ["https://evil.example/releases/tag/v99.3.0", "https://github.com/other/repo/releases/tag/v99.3.0", "/can1357/oh-my-pi/releases/tag/v99.3.0-rc.1", "/can1357/oh-my-pi/releases/tag/v99.3.0?token=hidden"] {
            releases.script(&url, Reply::redirect(location));
            assert!(releases.latest_stable_tag(repository).await.is_err(), "{location}");
        }
        assert_eq!(releases.requested(), [url]);
    }

    #[test]
    fn only_rate_limits_are_retried_and_relative_hints_win() {
        let headers = |pairs: &[(&'static str, &str)]| pairs.iter().map(|(name, value)| (reqwest::header::HeaderName::from_static(name), value.parse().unwrap())).collect::<reqwest::header::HeaderMap>();
        let now = 1_000_000;
        let reset = headers(&[("x-ratelimit-remaining", "0"), ("x-ratelimit-reset", "2000")]);
        assert_eq!(rate_limit_reset(StatusCode::FORBIDDEN, &reset, now), Some(2_000_000));
        assert_eq!(rate_limit_reset(StatusCode::TOO_MANY_REQUESTS, &reset, now), Some(2_000_000));
        assert_eq!(rate_limit_reset(StatusCode::FORBIDDEN, &headers(&[("retry-after", "30"), ("x-ratelimit-reset", "2000")]), now), Some(1_030_000));
        assert_eq!(rate_limit_reset(StatusCode::TOO_MANY_REQUESTS, &headers(&[]), now), Some(1_060_000));
        // A reset that already passed is due now, not in the past.
        assert_eq!(rate_limit_reset(StatusCode::FORBIDDEN, &headers(&[("x-ratelimit-remaining", "0"), ("x-ratelimit-reset", "1")]), now), Some(now));
        // Other refusals, and non-numeric hints, are ordinary failures.
        assert_eq!(rate_limit_reset(StatusCode::FORBIDDEN, &headers(&[("x-ratelimit-remaining", "12")]), now), None);
        assert_eq!(rate_limit_reset(StatusCode::FORBIDDEN, &headers(&[("retry-after", "soon")]), now), None);
        assert_eq!(rate_limit_reset(StatusCode::NOT_FOUND, &reset, now), None);
    }


    #[tokio::test]
    async fn refusal_reports_status_without_response_secrets() {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}/metadata?secret=hidden", listener.local_addr().unwrap());
        let task = tokio::spawn(async move {
            use tokio::io::{AsyncReadExt, AsyncWriteExt};
            let (mut socket, _) = listener.accept().await.unwrap();
            let mut buffer = [0; 1024];
            let _request = socket.read(&mut buffer).await.unwrap();
            socket.write_all(b"HTTP/1.1 404 Not Found\r\nContent-Length: 6\r\nX-RateLimit-Remaining: 0\r\nRetry-After: sensitive-value\r\nConnection: close\r\n\r\nsecret").await.unwrap();
        });
        let response = Releases::network().get(&Client::new(), &url).await.unwrap();
        let error = check_status(&url, response).unwrap_err();
        assert_eq!(error, ReleaseError::from("Release download refused (HTTP 404)"));
        assert!(Releases::network().get(&Client::new(), "https://user@github.com/").await.is_err());
        task.await.unwrap();
    }
}
