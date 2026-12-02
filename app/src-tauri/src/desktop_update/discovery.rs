use std::time::{Duration, SystemTime, UNIX_EPOCH};

use noli_update_manifest::{Feed, GithubRelease, MAX_MANIFEST_BYTES, MAX_RELEASE_JSON_BYTES, PUBLIC_KEY, Release, Target, VerifiedOffer, evaluate_release, select_payload};
use reqwest::{Client, Response, StatusCode, Url};
use semver::Version;

use super::{InstallChannel, OfferView};

pub(super) const CADENCE: Duration = Duration::from_secs(6 * 60 * 60);
const FIRST_RETRY: Duration = Duration::from_secs(15 * 60);

#[derive(Debug)]
pub(super) struct FetchError {
    pub message: String,
    pub retry_after: Option<Duration>,
}

impl FetchError {
    pub fn new(message: impl ToString) -> Self {
        Self { message: message.to_string(), retry_after: None }
    }

    pub fn retry_delay(&self, failures: u32) -> Duration {
        let backoff = FIRST_RETRY.saturating_mul(1 << failures.saturating_sub(1).min(5));
        backoff.min(CADENCE).max(self.retry_after.unwrap_or_default().min(CADENCE))
    }

    pub fn into_view(self, now: i64, failures: u32) -> (Duration, super::CheckError) {
        let delay = self.retry_delay(failures);
        (delay, super::CheckError { message: self.message, retry_at_ms: Some(now.saturating_add(delay.as_millis() as i64)) })
    }
}

fn epoch_ms(time: SystemTime) -> i64 {
    time.duration_since(UNIX_EPOCH).map_or(0, |d| i64::try_from(d.as_millis()).unwrap_or(i64::MAX))
}

pub(super) fn now_ms() -> i64 {
    epoch_ms(SystemTime::now())
}

fn rate_limit(response: &Response, now: SystemTime) -> Option<Duration> {
    let header = |name| response.headers().get(name)?.to_str().ok();
    let retry = header("retry-after").and_then(|value| {
        value.parse().ok().map(Duration::from_secs).or_else(|| {
            httpdate::parse_http_date(value).ok().map(|then| then.duration_since(now).unwrap_or_default())
        })
    });
    let reset = header("x-ratelimit-reset").and_then(|value| {
        let then = Duration::from_secs(value.parse().ok()?);
        Some(then.saturating_sub(now.duration_since(UNIX_EPOCH).unwrap_or_default()))
    });
    retry.max(reset)
}

pub(super) struct Discovery {
    client: Client,
    feed: Feed,
    pub public_key: String,
}

pub(super) struct Offer {
    pub view: OfferView,
    pub payload: Option<VerifiedOffer>,
    pub manifest_url: Option<String>,
    pub version: Version,
}

fn github_redirect(url: &Url) -> bool {
    url.scheme() == "https" && url.port_or_known_default() == Some(443)
        && matches!(url.host_str(), Some("github.com" | "objects.githubusercontent.com" | "release-assets.githubusercontent.com"))
}

#[cfg(any(feature = "qualification", test))]
fn loopback_origin(value: &str) -> Option<url_origin::Origin> {
    let url = Url::parse(value).ok()?;
    if url.scheme() != "http" || url.host_str() != Some("127.0.0.1") || !url.username().is_empty()
        || url.password().is_some() || url.fragment().is_some() || url.query().is_some() {
        return None;
    }
    Some(url_origin::Origin(url.port_or_known_default()?))
}

mod url_origin {
    // An isolated qualification feed accepts only redirects to the same port,
    // scheme and address. Production always passes None.
    #[derive(Eq, PartialEq)]
    pub(super) struct Origin(pub(super) u16);
}

impl Discovery {
    pub fn configured(current: &Version) -> Result<Self, FetchError> {
        #[cfg(feature = "qualification")]
        {
            let api = std::env::var("NOLI_UPDATE_QUALIFICATION_API").ok();
            let web = std::env::var("NOLI_UPDATE_QUALIFICATION_WEB").ok();
            let key = std::env::var("NOLI_UPDATE_QUALIFICATION_PUBKEY").ok();
            match (api, web, key) {
                (None, None, None) => {},
                (Some(api_base), Some(web_base), Some(key)) => return Self::qualification(current, Feed { api_base, web_base }, key),
                _ => return Err(FetchError::new("Qualification needs an API URL, web URL and throwaway public key.")),
            }
        }
        Self::new(current, Feed::official(), PUBLIC_KEY.into(), None)
    }

    #[cfg(any(feature = "qualification", test))]
    pub(super) fn qualification(current: &Version, feed: Feed, key: String) -> Result<Self, FetchError> {
        let origin = loopback_origin(&feed.api_base).filter(|origin| Some(origin) == loopback_origin(&feed.web_base).as_ref());
        let origin = origin.ok_or_else(|| FetchError::new("The qualification feed must use one http://127.0.0.1 origin."))?;
        Self::new(current, feed, key, Some(origin))
    }

    fn new(current: &Version, feed: Feed, public_key: String, qualification: Option<url_origin::Origin>) -> Result<Self, FetchError> {
        let client = Client::builder()
            .user_agent(format!("Noli/{current}"))
            .connect_timeout(Duration::from_secs(10))
            .read_timeout(Duration::from_secs(30))
            .referer(false)
            .no_proxy()
            .redirect(reqwest::redirect::Policy::custom(move |attempt| {
                let url = attempt.url();
                #[cfg(any(feature = "qualification", test))]
                let allowed = qualification.as_ref().map_or_else(|| github_redirect(url), |origin| {
                    url.scheme() == "http" && url.host_str() == Some("127.0.0.1")
                        && url.port_or_known_default() == Some(origin.0)
                });
                #[cfg(not(any(feature = "qualification", test)))]
                let allowed = { let _ = &qualification; github_redirect(url) };
                if attempt.previous().len() <= 3 && allowed && url.username().is_empty() && url.password().is_none() {
                    attempt.follow()
                } else {
                    attempt.error("The update feed redirected outside its allowed origin or exceeded three redirects")
                }
            }))
            .build().map_err(FetchError::new)?;
        Ok(Self { client, feed, public_key })
    }

    pub async fn get(&self, url: &str, limit: u64, timeout: Duration) -> Result<Response, FetchError> {
        let response = self.client.get(url).timeout(timeout).send().await.map_err(|err| {
            let message = if err.is_redirect() { "The update feed returned a disallowed redirect." }
                else { "Could not reach the desktop update feed. Check your internet connection and try again." };
            FetchError::new(message)
        })?;
        match response.status() {
            StatusCode::TOO_MANY_REQUESTS => return Err(FetchError {
                message: "GitHub has rate-limited desktop update checks. Try again later.".into(),
                retry_after: rate_limit(&response, SystemTime::now()),
            }),
            StatusCode::FORBIDDEN => {
                let retry = rate_limit(&response, SystemTime::now());
                if retry.is_some() {
                    return Err(FetchError { message: "GitHub has rate-limited desktop update checks. Try again later.".into(), retry_after: retry });
                }
            }
            _ => {}
        }
        if !response.status().is_success() {
            return Err(FetchError::new(format!("The desktop update feed returned HTTP {}.", response.status().as_u16())));
        }
        check_limit(response.content_length().unwrap_or_default(), limit)?;
        Ok(response)
    }

    async fn metadata(&self, url: &str, limit: u64) -> Result<Vec<u8>, FetchError> {
        let mut response = self.get(url, limit, Duration::from_secs(40)).await?;
        let mut bytes = Vec::new();
        while let Some(chunk) = read_chunk(&mut response).await? {
            let chunk = chunk.as_ref();
            check_limit(bytes.len() as u64 + chunk.len() as u64, limit)?;
            bytes.extend_from_slice(chunk);
        }
        Ok(bytes)
    }

    pub async fn discover(&self, current: &Version, target: Option<Target>, channel: &InstallChannel) -> Result<Option<Offer>, FetchError> {
        let response = self.metadata(&self.feed.latest_release_url(), MAX_RELEASE_JSON_BYTES).await?;
        let github: GithubRelease = serde_json::from_slice(&response).map_err(FetchError::new)?;
        let Release::Newer(release) = evaluate_release(&self.feed, current, &github).map_err(FetchError::new)? else { return Ok(None) };
        let payload = if let (Some(url), Some(target)) = (&release.manifest_url, target) {
            let manifest = self.metadata(url, MAX_MANIFEST_BYTES).await?;
            match select_payload(&self.feed, &release, &github, &manifest, target) {
                Ok(payload) => Some(payload),
                Err(noli_update_manifest::DiscoveryError::MissingTarget) => None,
                Err(error) => return Err(FetchError::new(error)),
            }
        } else { None };
        let published_ms = release.published_at.as_deref().and_then(|date| {
            time::OffsetDateTime::parse(date, &time::format_description::well_known::Rfc3339).ok()
        }).and_then(|date| i64::try_from(date.unix_timestamp_nanos() / 1_000_000).ok());
        let id = payload.as_ref().map_or_else(|| format!("release:{}", release.tag), |payload| payload.offer_id.clone());
        let self_install = channel.can_install() && payload.as_ref().is_some_and(|payload| payload.target.self_install_enabled());
        Ok(Some(Offer {
            view: OfferView { id, version: release.version.to_string(), tag: release.tag, release_url: release.release_url, published_ms, self_install },
            payload,
            manifest_url: release.manifest_url,
            version: release.version,
        }))
    }
}

pub(super) async fn read_chunk(response: &mut Response) -> Result<Option<impl AsRef<[u8]> + use<>>, FetchError> {
    response.chunk().await.map_err(|_| FetchError::new("The update download was interrupted. Try again."))
}

pub(super) fn check_limit(size: u64, limit: u64) -> Result<(), FetchError> {
    if size > limit {
        return Err(FetchError::new("The update feed exceeded the allowed download size."));
    }
    Ok(())
}
