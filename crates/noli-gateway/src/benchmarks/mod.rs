//! Publisher-verified public Auto measurements, immediately usable offline.
//! Provider discovery and credentials never participate in this metadata feed.
mod cache;
mod schema;

use std::fmt;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use ed25519_dalek::VerifyingKey;
use parking_lot::RwLock;
use reqwest::header::{ETAG, IF_MODIFIED_SINCE, IF_NONE_MATCH, LAST_MODIFIED};
use reqwest::{Client, StatusCode};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use tokio::sync::{Mutex, OwnedMutexGuard};
use tokio_util::sync::CancellationToken;
use url::Url;

use crate::store::StoreError;
use cache::Cache;
use schema::{MAX_DOCUMENT_BYTES, invalid};
pub use schema::{PUBLISHER_PUBLIC_KEY_HEX, Record, RecordExclusion, SOURCE, Snapshot};

pub const DEFAULT_FEED_URL: &str = "https://raw.githubusercontent.com/MelonSmasher/model-data/refs/heads/main/models.json";
pub const REFRESH_INTERVAL_MS: i64 = 8 * 60 * 60 * 1000;
pub const MAX_JITTER_MS: i64 = 5 * 60 * 1000;
const RETRY_INTERVAL_MS: i64 = 5 * 60 * 1000;
const MAX_VALIDATOR_BYTES: usize = 1024;
const BUNDLED_DOCUMENT: &[u8] = include_bytes!(env!("NOLI_BENCHMARK_BUNDLE_PATH"));

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Status {
    pub source: String,
    pub snapshot_id: Option<String>,
    pub digest: Option<String>,
    pub origin: String,
    pub checked_ms: Option<i64>,
    pub published_ms: Option<i64>,
    pub stale: bool,
    pub status: String,
}

struct Config {
    client: Client,
    url: Url,
    key: VerifyingKey,
    key_hex: String,
    cache_path: PathBuf,
    jitter_ms: i64,
}

#[derive(Default)]
struct State {
    snapshot: Option<Arc<Snapshot>>,
    document: Option<Arc<String>>,
    etag: Option<String>,
    last_modified: Option<String>,
    checked_ms: Option<i64>,
    origin: String,
    status: String,
}

pub struct Feed {
    config: Config,
    state: Arc<RwLock<State>>,
    refresh_lock: Arc<Mutex<()>>,
}

impl fmt::Debug for Feed {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Feed").field("has_snapshot", &self.state.read().snapshot.is_some()).finish()
    }
}

impl Feed {
    /// The ordinary installation always has the pinned public identity and a
    /// verified bundled baseline. Construction does no network/provider work.
    pub fn from_env(data_dir: &Path) -> Result<Self, StoreError> {
        Self::construct(data_dir, DEFAULT_FEED_URL, PUBLISHER_PUBLIC_KEY_HEX, Some(BUNDLED_DOCUMENT))
    }

    /// Explicit endpoint and public key for controlled qualification fixtures.
    /// A custom key never implicitly authenticates the publisher's bundled data.
    pub fn new(data_dir: &Path, url: &str, key: &str) -> Result<Self, StoreError> {
        Self::construct(data_dir, url, key, None)
    }

    fn construct(data_dir: &Path, url: &str, key: &str, bundled: Option<&[u8]>) -> Result<Self, StoreError> {
        if url.len() > 2048 { return Err(invalid("benchmark URL exceeds bounds")); }
        let url = Url::parse(url).map_err(|_| invalid("benchmark URL is invalid"))?;
        if !allowed_url(&url) || url.query().is_some() || url.fragment().is_some() {
            return Err(invalid("benchmark URL requires HTTPS or loopback HTTP without credentials, query, or fragment"));
        }
        let key = parse_key(key)?;
        let key_hex = hex(key.as_bytes());
        let mut binding = Sha256::new();
        binding.update(url.as_str().as_bytes());
        binding.update([0]);
        binding.update(key.as_bytes());
        let cache_path = data_dir.join("benchmarks").join(format!("{}.json", hex(&binding.finalize())));
        let client = Client::builder()
            .connect_timeout(Duration::from_secs(10)).read_timeout(Duration::from_secs(10)).timeout(Duration::from_secs(30))
            .redirect(reqwest::redirect::Policy::custom(|attempt| {
                if attempt.previous().len() >= 5 || !allowed_url(attempt.url())
                    || attempt.url().query().is_some() || attempt.url().fragment().is_some()
                    || (attempt.previous().first().is_some_and(|url| url.scheme() == "https") && attempt.url().scheme() != "https")
                { attempt.stop() } else { attempt.follow() }
            }))
            .user_agent("noli-benchmark-feed/2").build().map_err(|_| invalid("benchmark HTTP client initialization failed"))?;
        let jitter_ms = (uuid::Uuid::new_v4().as_u128() % (MAX_JITTER_MS as u128 + 1)) as i64;
        let config = Config { client, url, key, key_hex, cache_path, jitter_ms };
        let mut state = load_cache(&config, clock_ms());
        if state.snapshot.is_none() {
            if let Some(bytes) = bundled {
                let snapshot = schema::verify(bytes, &config.key)?;
                let document = std::str::from_utf8(bytes).map_err(|_| invalid("bundled benchmark is not UTF-8"))?.to_owned();
                state.snapshot = Some(Arc::new(snapshot));
                state.document = Some(Arc::new(document));
                state.origin = "bundled".into();
                state.status = "verified_bundled".into();
            } else {
                state.origin = "none".into();
                state.status = "unavailable".into();
            }
        }
        Ok(Self { config, state: Arc::new(RwLock::new(state)), refresh_lock: Arc::new(Mutex::new(())) })
    }

    pub fn snapshot(&self) -> Option<Arc<Snapshot>> { self.state.read().snapshot.clone() }

    /// One lock boundary freezes provenance and the exact measured snapshot.
    pub fn boundary(&self) -> (Option<Arc<Snapshot>>, Status) { self.boundary_at(clock_ms()) }

    pub fn boundary_at(&self, now_ms: i64) -> (Option<Arc<Snapshot>>, Status) {
        let state = self.state.read();
        let snapshot = state.snapshot.as_ref();
        let status = Status {
            source: snapshot.map_or_else(|| SOURCE.into(), |snapshot| snapshot.source.clone()),
            snapshot_id: snapshot.map(|snapshot| snapshot.snapshot_id.clone()),
            digest: snapshot.map(|snapshot| snapshot.digest.clone()),
            origin: state.origin.clone(), checked_ms: state.checked_ms,
            published_ms: snapshot.and_then(|snapshot| snapshot.published_ms),
            stale: state.checked_ms.is_none_or(|checked| now_ms.saturating_sub(checked) >= REFRESH_INTERVAL_MS),
            status: state.status.clone(),
        };
        (state.snapshot.clone(), status)
    }

    pub fn status(&self) -> Status { self.boundary().1 }

    /// Due is based on durable successful checks, not process uptime. Jitter is
    /// bounded and changes scheduling only, never the claimed checked freshness.
    pub fn next_refresh_ms(&self) -> i64 {
        self.state.read().checked_ms.map_or(0, |checked| checked.saturating_add(REFRESH_INTERVAL_MS).saturating_add(self.config.jitter_ms))
    }

    pub fn is_due(&self, now_ms: i64) -> bool { now_ms >= self.next_refresh_ms() }

    pub async fn refresh_due(&self, now_ms: i64) -> Result<bool, StoreError> {
        if !self.is_due(now_ms) { return Ok(false); }
        let guard = self.refresh_lock.clone().lock_owned().await;
        if !self.is_due(now_ms) { return Ok(false); }
        self.fetch(now_ms, guard).await?;
        Ok(true)
    }

    /// Explicit qualification/manual check. Runtime scheduling uses refresh_due.
    pub async fn refresh(&self, now_ms: i64) -> Result<(), StoreError> {
        let guard = self.refresh_lock.clone().lock_owned().await;
        self.fetch(now_ms, guard).await
    }

    async fn fetch(&self, now_ms: i64, guard: OwnedMutexGuard<()>) -> Result<(), StoreError> {
        let result = self.fetch_verified(now_ms, guard).await;
        if result.is_err() { self.state.write().status = "refresh_failed_retaining_last_good".into(); }
        result
    }

    async fn fetch_verified(&self, now_ms: i64, guard: OwnedMutexGuard<()>) -> Result<(), StoreError> {
        if now_ms < 0 { return Err(invalid("benchmark check time is invalid")); }
        let config = &self.config;
        let mut request = config.client.get(config.url.clone());
        let conditional;
        {
            let state = self.state.read();
            conditional = state.etag.is_some() || state.last_modified.is_some();
            if let Some(etag) = &state.etag { request = request.header(IF_NONE_MATCH, etag); }
            if let Some(modified) = &state.last_modified { request = request.header(IF_MODIFIED_SINCE, modified); }
        }
        let mut response = request.send().await.map_err(|_| invalid("benchmark fetch failed"))?;
        let etag = response.headers().get(ETAG).and_then(header_validator);
        let last_modified = response.headers().get(LAST_MODIFIED).and_then(header_validator);
        let next = if response.status() == StatusCode::NOT_MODIFIED {
            let state = self.state.read();
            if !conditional || state.snapshot.is_none() || state.document.is_none() {
                return Err(invalid("benchmark returned unrequested not-modified without a snapshot"));
            }
            State { snapshot: state.snapshot.clone(), document: state.document.clone(), etag: etag.or_else(|| state.etag.clone()),
                last_modified: last_modified.or_else(|| state.last_modified.clone()), checked_ms: Some(now_ms), origin: state.origin.clone(), status: "verified_not_modified".into() }
        } else {
            if response.status() != StatusCode::OK { return Err(invalid("benchmark fetch returned an unsuccessful status")); }
            if response.content_length().is_some_and(|length| length > MAX_DOCUMENT_BYTES as u64) { return Err(invalid("benchmark response exceeds bounds")); }
            let mut bytes = Vec::with_capacity(response.content_length().unwrap_or(0) as usize);
            while let Some(chunk) = response.chunk().await.map_err(|_| invalid("benchmark response was interrupted"))? {
                if bytes.len().saturating_add(chunk.len()) > MAX_DOCUMENT_BYTES { return Err(invalid("benchmark response exceeds bounds")); }
                bytes.extend_from_slice(&chunk);
            }
            let snapshot = schema::verify(&bytes, &config.key)?;
            let document = String::from_utf8(bytes).map_err(|_| invalid("benchmark response is not UTF-8"))?;
            // Publisher authenticates no monotonic revision or publication date.
            // Do not invent rollback ordering from fetch time or GitHub headers.
            State { snapshot: Some(Arc::new(snapshot)), document: Some(Arc::new(document)), etag, last_modified,
                checked_ms: Some(now_ms), origin: "network".into(), status: "verified".into() }
        };
        let path = config.cache_path.clone();
        let state = self.state.clone();
        let config_url = config.url.to_string();
        let config_key = config.key_hex.clone();
        tokio::task::spawn_blocking(move || {
            // Hold single flight through the atomic disk/state commit even when
            // the async caller is cancelled during this non-cancellable write.
            let _guard = guard;
            let cache = Cache {
                version: 1,
                url: config_url,
                public_key: config_key,
                document: next
                    .document
                    .as_ref()
                    .ok_or_else(|| invalid("benchmark document is absent"))?
                    .as_str(),
                etag: next.etag.clone(),
                last_modified: next.last_modified.clone(),
                checked_ms: now_ms,
            };
            cache::write(&path, &cache)?;
            *state.write() = next;
            Ok::<(), StoreError>(())
        }).await.map_err(|_| invalid("benchmark cache writer was interrupted"))??;
        Ok(())
    }

    /// Asynchronous metadata-only startup refresh, eight-hour due checks, bounded
    /// splay, durable 304 freshness and bounded retries. Never blocks chat startup.
    pub async fn run(self: Arc<Self>, cancel: CancellationToken) {
        let mut retry_after = 0;
        loop {
            let now = clock_ms();
            let due = self.next_refresh_ms().max(retry_after);
            let delay = if due == 0 { self.config.jitter_ms } else { due.saturating_sub(now).max(0) };
            tokio::select! { biased; _ = cancel.cancelled() => return, _ = tokio::time::sleep(Duration::from_millis(delay as u64)) => {} }
            tokio::select! {
                biased;
                _ = cancel.cancelled() => return,
                result = self.refresh_due(clock_ms()) => {
                    if result.is_err() {
                        tracing::warn!("benchmark refresh rejected; retaining verified last-good snapshot");
                        retry_after = clock_ms().saturating_add(RETRY_INTERVAL_MS).saturating_add(self.config.jitter_ms);
                    } else { retry_after = 0; }
                }
            }
        }
    }
}

fn load_cache(config: &Config, now_ms: i64) -> State {
    let result: Result<State, StoreError> = (|| {
        let Some(cache) = cache::read(&config.cache_path)? else {
            return Ok(State::default());
        };
        if cache.version != 1
            || cache.url != config.url.as_str()
            || cache.public_key != config.key_hex
            || cache.checked_ms < 0
            || cache.checked_ms > now_ms.saturating_add(5 * 60 * 1000)
        {
            return Err(invalid("benchmark cache binding or freshness mismatch"));
        }
        let snapshot = schema::verify(cache.document.as_bytes(), &config.key)?;
        Ok(State { snapshot: Some(Arc::new(snapshot)), document: Some(Arc::new(cache.document)),
            etag: cache.etag.filter(|value| valid_validator(value)), last_modified: cache.last_modified.filter(|value| valid_validator(value)),
            checked_ms: Some(cache.checked_ms), origin: "cache".into(), status: "verified_cache".into() })
    })();
    result.unwrap_or_else(|_| { tracing::warn!("benchmark cache rejected; using verified bundled baseline"); State::default() })
}

fn allowed_url(url: &Url) -> bool {
    if !url.username().is_empty() || url.password().is_some() { return false; }
    match url.scheme() {
        "https" => url.host().is_some(),
        "http" => match url.host() { Some(url::Host::Ipv4(address)) => address.is_loopback(), Some(url::Host::Ipv6(address)) => address.is_loopback(), _ => false },
        _ => false,
    }
}
fn valid_validator(value: &str) -> bool { !value.is_empty() && value.len() <= MAX_VALIDATOR_BYTES && value.bytes().all(|byte| (0x20..=0x7e).contains(&byte)) }
fn header_validator(value: &reqwest::header::HeaderValue) -> Option<String> { value.to_str().ok().filter(|value| valid_validator(value)).map(str::to_owned) }
fn parse_key(value: &str) -> Result<VerifyingKey, StoreError> {
    if value.len() != 64 { return Err(invalid("benchmark public key requires 32 hexadecimal bytes")); }
    let mut bytes = [0_u8; 32];
    for (index, pair) in value.as_bytes().chunks_exact(2).enumerate() {
        bytes[index] = digit(pair[0]).ok_or_else(|| invalid("benchmark public key is not hexadecimal"))? * 16
            + digit(pair[1]).ok_or_else(|| invalid("benchmark public key is not hexadecimal"))?;
    }
    let key = VerifyingKey::from_bytes(&bytes).map_err(|_| invalid("benchmark public key is invalid"))?;
    if key.is_weak() { return Err(invalid("benchmark public key is weak")); }
    Ok(key)
}
fn digit(byte: u8) -> Option<u8> { match byte { b'0'..=b'9' => Some(byte - b'0'), b'a'..=b'f' => Some(byte - b'a' + 10), b'A'..=b'F' => Some(byte - b'A' + 10), _ => None } }
fn hex(bytes: &[u8]) -> String {
    const DIGITS: &[u8; 16] = b"0123456789abcdef";
    let mut result = String::with_capacity(bytes.len() * 2);
    for byte in bytes { result.push(DIGITS[(byte >> 4) as usize] as char); result.push(DIGITS[(byte & 15) as usize] as char); }
    result
}
fn clock_ms() -> i64 { SystemTime::now().duration_since(UNIX_EPOCH).ok().and_then(|duration| i64::try_from(duration.as_millis()).ok()).unwrap_or(0) }

#[cfg(test)]
#[allow(clippy::expect_used, clippy::unwrap_used)]
mod tests {
    use super::*;
    use crate::Effort;
    use serde_json::{Value, json};
    use tempfile::TempDir;

    const PINNED_DOCUMENT: &[u8] = include_bytes!("bundled/models.json");

    #[test]
    fn repository_pinned_offline_baseline_matches_provenance() {
        // Keep the repository pin covered even when build.rs embeds a release artifact.
        let root = TempDir::new().unwrap();
        let feed = Feed::construct(root.path(), DEFAULT_FEED_URL, PUBLISHER_PUBLIC_KEY_HEX, Some(PINNED_DOCUMENT)).unwrap();
        let (snapshot, status) = feed.boundary_at(0);
        let snapshot = snapshot.unwrap();
        let provenance: Value = serde_json::from_str(include_str!("bundled/provenance.json")).unwrap();
        assert_eq!(status.origin, "bundled"); assert_eq!(status.status, "verified_bundled"); assert!(status.stale);
        assert_eq!(status.checked_ms, None); assert_eq!(status.published_ms, None);
        assert_eq!(snapshot.original_models.len(), 696);
        assert_eq!(provenance["records"], json!(snapshot.original_models.len()));
        assert_eq!(provenance["source_url"], DEFAULT_FEED_URL);
        assert_eq!(provenance["sha256"], snapshot.digest);
        assert_eq!(provenance["snapshot_id"], snapshot.snapshot_id);
        assert_eq!(provenance["public_key_sha256"], hex(&Sha256::digest(parse_key(PUBLISHER_PUBLIC_KEY_HEX).unwrap().as_bytes())));
        assert_eq!(provenance["signature_algorithm"], "Ed25519");
        assert_eq!(provenance["canonicalization"], "js-sorted-keys-v1");
        assert!(provenance["published_ms"].is_null());
        assert_eq!(snapshot.digest, hex(&Sha256::digest(PINNED_DOCUMENT)));
        assert_eq!(snapshot.records.len() + snapshot.exclusions.len(), snapshot.original_models.len());
        assert!(snapshot.records.iter().all(|row| !row.estimated && !row.deprecated));
        assert!(snapshot.records.iter().any(|row| row.upstream_models.iter().any(|model| model == "gpt-6.1-sol") && row.effort == Some(Effort::Medium)));
        assert!(snapshot.exclusions.iter().any(|row| row.reason == "estimated_measurement"));
        assert!(!root.path().join("benchmarks").exists());
    }

    #[test]
    fn bundled_baseline_rejects_tampering_and_wrong_identity() {
        let root = TempDir::new().unwrap();
        let mut document: Value = serde_json::from_slice(PINNED_DOCUMENT).unwrap();
        let estimated = document["models"][0]["estimated"].as_bool().unwrap();
        document["models"][0]["estimated"] = json!(!estimated);
        let tampered = serde_json::to_vec(&document).unwrap();
        assert!(Feed::construct(root.path(), DEFAULT_FEED_URL, PUBLISHER_PUBLIC_KEY_HEX, Some(&tampered)).is_err());
        let other_key = include_str!("fixtures/canonical.public.hex").trim();
        assert!(Feed::construct(root.path(), DEFAULT_FEED_URL, other_key, Some(PINNED_DOCUMENT)).is_err());
        assert!(!root.path().join("benchmarks").exists());
    }
}
