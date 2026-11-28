//! Refreshes Claude models directly from Anthropic's public Claude Code catalog.
//!
//! Fetches use an unauthenticated HTTPS client, never an account credential or
//! the inference transport. A bounded, validated document is persisted before
//! publication; upstream counters fence rollback independently of the embedded
//! offline floor. A new model needs neither a Noli release nor a mirror update.
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use noli_gateway::provider::anthropic::models::{self, ClaudeCatalog, MAX_DOCUMENT_BYTES};
use parking_lot::Mutex;
use reqwest::{Client, StatusCode};
use serde::{Deserialize, Serialize};
use tokio_util::sync::CancellationToken;

use crate::release_http::{self, Releases};

pub(crate) const URL: &str = "https://downloads.claude.ai/model-catalog/v1/catalog.json";
const REFRESH_INTERVAL: Duration = Duration::from_secs(60 * 60);
const RETRY_INTERVAL: Duration = Duration::from_secs(60 * 60);
const CACHE_VERSION: u32 = 1;
const MAX_VALIDATOR: usize = 1024;

/// Where the catalog in effect came from.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Origin { Embedded, Persisted, Fetched }

/// The outcome of one refresh.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Refresh {
    /// A newer document was validated, persisted and installed.
    Installed(u64),
    /// `304 Not Modified`.
    Unchanged,
    /// A valid document whose `catalog_version` is not newer: ignored.
    NotNewer(u64),
}

/// The persisted last-good document, bound to its source URL.
#[derive(Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Cache {
    version: u32,
    url: String,
    etag: Option<String>,
    checked_ms: i64,
    document: String,
}

struct State {
    catalog: Arc<ClaudeCatalog>,
    origin: Origin,
    /// Validator of the persisted document (only that document's).
    etag: Option<String>,
}

pub(crate) struct ClaudeModelsFeed {
    releases: Releases,
    client: Client,
    url: String,
    path: PathBuf,
    state: Mutex<State>,
    refresh: tokio::sync::Mutex<()>,
    /// Makes an accepted catalog effective (process install + catalog rebuild).
    publish: Box<dyn Fn(Arc<ClaudeCatalog>) + Send + Sync>,
}

impl std::fmt::Debug for ClaudeModelsFeed {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ClaudeModelsFeed").field("url", &self.url).finish_non_exhaustive()
    }
}

impl ClaudeModelsFeed {
    /// Loads and publishes a valid persisted upstream document. No network.
    /// Caches from the former mirror are rejected by their source URL.
    pub(crate) fn open(
        data_dir: &Path,
        url: &str,
        releases: Releases,
        publish: Box<dyn Fn(Arc<ClaudeCatalog>) + Send + Sync>,
    ) -> Result<Self, String> {
        let client = Client::builder().https_only(true).redirect(reqwest::redirect::Policy::none())
            .connect_timeout(Duration::from_secs(15)).timeout(Duration::from_secs(60)).user_agent("Noli-model-catalog")
            .build().map_err(|_| "Could not initialize the Claude model catalog client".to_owned())?;
        let path = data_dir.join("claude-models").join("catalog.json");
        let embedded = models::embedded();
        let state = match read_cache(&path, url) {
            Some((catalog, etag)) if catalog.is_newer_than(&embedded) => {
                let catalog = Arc::new(catalog);
                publish(catalog.clone());
                State { catalog, origin: Origin::Persisted, etag }
            }
            _ => State { catalog: embedded, origin: Origin::Embedded, etag: None },
        };
        Ok(Self { releases, client, url: url.to_owned(), path, state: Mutex::new(state), refresh: tokio::sync::Mutex::new(()), publish })
    }

    /// The catalog this feed holds and where it came from.
    #[cfg(test)]
    pub(crate) fn current(&self) -> (Arc<ClaudeCatalog>, Origin) {
        let state = self.state.lock();
        (state.catalog.clone(), state.origin)
    }

    /// One conditional fetch. A rejected document never replaces what is held.
    pub(crate) async fn refresh(&self, now_ms: i64) -> Result<Refresh, String> {
        // Single-flight refresh ownership only: readers and inference never
        // take this gate, and state guards are released before network/disk I/O.
        let _single = self.refresh.lock().await;
        let (etag, held) = {
            let state = self.state.lock();
            (state.etag.clone().filter(|_| state.origin != Origin::Embedded), state.catalog.clone())
        };
        let response = self.releases.get_with(&self.client, &self.url, etag.as_deref()).await.map_err(|error| error.message)?;
        if response.status() == StatusCode::NOT_MODIFIED {
            if etag.is_none() { return Err("Claude model catalog answered an unconditional request with 304".into()); }
            return Ok(Refresh::Unchanged);
        }
        let response = release_http::check_status(&self.url, response).map_err(|error| error.message)?;
        if response.status() != StatusCode::OK { return Err("Claude model catalog returned an unexpected status".into()); }
        let validator = response.headers().get(reqwest::header::ETAG).and_then(|value| value.to_str().ok())
            .filter(|value| !value.is_empty() && value.len() <= MAX_VALIDATOR && value.bytes().all(|byte| (0x20..=0x7e).contains(&byte)))
            .map(str::to_owned);
        let bytes = release_http::body(&self.url, response, MAX_DOCUMENT_BYTES).await.map_err(|error| error.message)?;
        let (catalog, bytes) = tokio::task::spawn_blocking(move || {
            ClaudeCatalog::parse_upstream(&bytes).map(|catalog| (catalog, bytes))
        }).await.map_err(|_| "Claude model catalog parser was interrupted".to_owned())?
            .map_err(|error| error.to_string())?;
        if !catalog.is_newer_than(&held) { return Ok(Refresh::NotNewer(catalog.catalog_version)); }
        let document = String::from_utf8(bytes).map_err(|_| "Claude model catalog is not UTF-8".to_owned())?;
        let cache = Cache { version: CACHE_VERSION, url: self.url.clone(), etag: validator.clone(), checked_ms: now_ms, document };
        let path = self.path.clone();
        tokio::task::spawn_blocking(move || write_cache(&path, &cache)).await.map_err(|_| "Claude model catalog writer was interrupted".to_owned())??;
        let catalog = Arc::new(catalog);
        let version = catalog.catalog_version;
        *self.state.lock() = State { catalog: catalog.clone(), origin: Origin::Fetched, etag: validator };
        (self.publish)(catalog);
        Ok(Refresh::Installed(version))
    }

    /// At startup and hourly; no work between deadlines. Cancellation drops
    /// an in-flight network request instead of waiting for its timeout.
    pub(crate) async fn run(self: Arc<Self>, cancel: CancellationToken) {
        loop {
            let result = tokio::select! {
                biased;
                _ = cancel.cancelled() => return,
                result = self.refresh(crate::reactor::now_ms()) => result,
            };
            let wait = match result {
                Ok(Refresh::Installed(version)) => {
                    tracing::info!(version, "Claude model catalog updated");
                    REFRESH_INTERVAL
                }
                Ok(Refresh::NotNewer(version)) => {
                    tracing::debug!(version, "published Claude model catalog is not newer; ignored");
                    REFRESH_INTERVAL
                }
                Ok(Refresh::Unchanged) => REFRESH_INTERVAL,
                Err(error) => {
                    tracing::warn!(%error, "Claude model catalog refresh failed; keeping the catalog in effect");
                    RETRY_INTERVAL
                }
            };
            tokio::select! {
                biased;
                _ = cancel.cancelled() => return,
                _ = tokio::time::sleep(wait) => {}
            }
        }
    }
}

/// The production publication: install process-wide and rebuild catalogs.
pub(crate) fn publisher(store: Arc<noli_gateway::ledger::store::GatewayStore>) -> Box<dyn Fn(Arc<ClaudeCatalog>) + Send + Sync> {
    Box::new(move |catalog| {
        if models::install(catalog) { store.bump_catalog_generation(); }
    })
}

fn read_cache(path: &Path, url: &str) -> Option<(ClaudeCatalog, Option<String>)> {
    let metadata = std::fs::symlink_metadata(path).ok()?;
    // JSON-encoding the document may expand escapes.
    if !metadata.is_file() || metadata.len() > (MAX_DOCUMENT_BYTES * 2 + 16 * 1024) as u64 {
        tracing::warn!("persisted Claude model catalog rejected");
        return None;
    }
    let result = (|| {
        let mut bytes = Vec::new();
        std::io::Read::read_to_end(&mut noli_platform::fs::open(path).ok()?, &mut bytes).ok()?;
        let cache: Cache = serde_json::from_slice(&bytes).ok()?;
        if cache.version != CACHE_VERSION || cache.url != url { return None; }
        let catalog = ClaudeCatalog::parse_upstream(cache.document.as_bytes()).ok()?;
        Some((catalog, cache.etag.filter(|etag| etag.len() <= MAX_VALIDATOR)))
    })();
    if result.is_none() { tracing::warn!("persisted Claude model catalog rejected"); }
    result
}

/// Publish only after both the new file and its directory entry are durable.
fn write_cache(path: &Path, cache: &Cache) -> Result<(), String> {
    use std::io::Write;
    let failed = || "Could not persist the Claude model catalog".to_owned();
    let bytes = serde_json::to_vec(cache).map_err(|_| failed())?;
    let parent = path.parent().ok_or_else(failed)?;
    std::fs::create_dir_all(parent).map_err(|_| failed())?;
    let temp = parent.join(format!(".catalog-{}.tmp", uuid::Uuid::new_v4()));
    let result = (|| {
        let mut file = noli_platform::fs::open_options().write(true).create_new(true).open(&temp).map_err(|_| failed())?;
        file.write_all(&bytes).map_err(|_| failed())?;
        file.sync_all().map_err(|_| failed())?;
        std::fs::rename(&temp, path).map_err(|_| failed())?;
        noli_platform::fs::sync_dir(parent).map_err(|_| failed())
    })();
    if result.is_err() { let _ = std::fs::remove_file(&temp); }
    result
}

#[cfg(test)]
#[path = "claude_models_tests.rs"]
mod tests;
