#![allow(clippy::unwrap_used)]
use super::*;
use crate::release_http::Reply;
use serde_json::{Value, json};

const UPSTREAM: &str = include_str!("../../noli-gateway/tests/support/claude-catalog.json");
fn document(version: u64) -> Vec<u8> {
    let mut value: Value = serde_json::from_str(UPSTREAM).unwrap();
    value["version"] = json!(version);
    serde_json::to_vec(&value).unwrap()
}
fn ok(body: Vec<u8>, etag: &str) -> Reply {
    Reply { status: 200, headers: vec![("etag".into(), etag.into())], body }
}
fn feed(dir: &Path, releases: &Releases) -> (ClaudeModelsFeed, Arc<Mutex<Vec<u64>>>) {
    let published = Arc::new(Mutex::new(Vec::new()));
    let record = published.clone();
    let feed = ClaudeModelsFeed::open(dir, URL, releases.clone(),
        Box::new(move |catalog: Arc<ClaudeCatalog>| record.lock().push(catalog.catalog_version))).unwrap();
    (feed, published)
}

#[tokio::test]
async fn upstream_additions_publish_persist_and_refresh_conditionally_without_noop_writes() {
    let dir = tempfile::tempdir().unwrap();
    let releases = Releases::default();
    let (first, published) = feed(dir.path(), &releases);
    assert_eq!(first.current().1, Origin::Embedded);
    assert!(first.current().0.model("claude-fable-5-2").is_none());
    // Native version 1 must supersede embedded version 1: separate counters.
    releases.push(URL, ok(document(1), "\"v1\""));
    assert_eq!(first.refresh(1).await.unwrap(), Refresh::Installed(1));
    assert_eq!(releases.validators(URL), [None]);
    let model = first.current().0.listed().iter().find(|model| model.id == "claude-fable-5-2").unwrap().clone();
    assert_eq!(model.capabilities.unwrap().max_output_tokens, Some(128_000));
    assert_eq!(*published.lock(), [1]);

    let path = dir.path().join("claude-models/catalog.json");
    let saved = std::fs::read(&path).unwrap();
    let modified = std::fs::metadata(&path).unwrap().modified().unwrap();
    releases.push(URL, Reply::status(304, &[]));
    assert_eq!(first.refresh(2).await.unwrap(), Refresh::Unchanged);
    releases.push(URL, ok(document(1), "\"same\""));
    assert_eq!(first.refresh(3).await.unwrap(), Refresh::NotNewer(1));
    assert_eq!(std::fs::read(&path).unwrap(), saved);
    assert_eq!(std::fs::metadata(&path).unwrap().modified().unwrap(), modified);
    assert_eq!(*published.lock(), [1]);

    releases.push(URL, ok(document(5), "\"v5\""));
    assert_eq!(first.refresh(4).await.unwrap(), Refresh::Installed(5));
    releases.push(URL, ok(document(3), "\"v3\""));
    assert_eq!(first.refresh(5).await.unwrap(), Refresh::NotNewer(3));
    let (second, republished) = feed(dir.path(), &releases);
    assert_eq!((second.current().0.catalog_version, second.current().1), (5, Origin::Persisted));
    assert!(second.current().0.listed().iter().any(|model| model.id == "claude-fable-5-2"));
    assert_eq!(*republished.lock(), [5]);
    releases.push(URL, Reply::status(304, &[]));
    assert_eq!(second.refresh(6).await.unwrap(), Refresh::Unchanged);
    assert_eq!(releases.validators(URL).last().unwrap().as_deref(), Some("\"v5\""));
}

#[tokio::test]
async fn rejected_documents_preserve_last_good_models_and_cache() {
    let dir = tempfile::tempdir().unwrap();
    let releases = Releases::default();
    let (feed, published) = feed(dir.path(), &releases);
    releases.push(URL, Reply::status(304, &[]));
    assert!(feed.refresh(1).await.is_err(), "no unconditional 304");
    releases.push(URL, ok(document(1), "\"v1\""));
    feed.refresh(2).await.unwrap();
    let path = dir.path().join("claude-models/catalog.json");
    let saved = std::fs::read(&path).unwrap();
    let mut unknown: Value = serde_json::from_slice(&document(9)).unwrap();
    unknown["headers"] = json!({"anthropic-beta": "x"});
    let mut oversize = document(9);
    oversize.extend(std::iter::repeat_n(b' ', MAX_DOCUMENT_BYTES));
    for reply in [
        ok(b"{not json".to_vec(), "\"a\""),
        ok(serde_json::to_vec(&unknown).unwrap(), "\"b\""),
        ok(oversize, "\"c\""),
        Reply::status(404, &[]),
        Reply::status(500, &[]),
    ] {
        releases.push(URL, reply);
        assert!(feed.refresh(3).await.is_err());
        assert_eq!(feed.current().0.catalog_version, 1);
        assert!(feed.current().0.listed().iter().any(|model| model.id == "claude-fable-5-2"));
        assert_eq!(std::fs::read(&path).unwrap(), saved);
    }
    assert_eq!(*published.lock(), [1]);
}

#[test]
fn corrupt_or_old_mirror_caches_fall_back_without_reusing_their_validator() {
    let dir = tempfile::tempdir().unwrap();
    let releases = Releases::default();
    let path = dir.path().join("claude-models/catalog.json");
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    for cache in [
        json!({"version":1,"url":"https://raw.githubusercontent.com/MelonSmasher/noli-models/main/claude-models.json","etag":"old","checked_ms":1,"document":models::EMBEDDED}),
        json!({"version":1,"url":URL,"etag":"old","checked_ms":1,"document":"{}"}),
    ] {
        std::fs::write(&path, serde_json::to_vec(&cache).unwrap()).unwrap();
        let reopened = ClaudeModelsFeed::open(dir.path(), URL, releases.clone(), Box::new(|_| {})).unwrap();
        assert_eq!(reopened.current().1, Origin::Embedded);
        assert!(reopened.state.lock().etag.is_none());
    }
}

#[tokio::test(start_paused = true)]
async fn refresh_is_idle_between_hourly_deadlines_and_stops_on_cancellation() {
    let dir = tempfile::tempdir().unwrap();
    let releases = Releases::default();
    // Failure is synchronous in the scripted transport: no blocking disk job
    // can let paused Tokio time auto-advance while the first pass is pending.
    releases.script(URL, Reply::status(503, &[]));
    let (feed, _) = feed(dir.path(), &releases);
    let cancel = CancellationToken::new();
    let task = tokio::spawn(Arc::new(feed).run(cancel.clone()));
    tokio::task::yield_now().await;
    assert_eq!(releases.requests(URL), 1);
    tokio::time::advance(REFRESH_INTERVAL - Duration::from_secs(1)).await;
    tokio::task::yield_now().await;
    assert_eq!(releases.requests(URL), 1);
    assert!(!dir.path().join("claude-models/catalog.json").exists());
    tokio::time::advance(Duration::from_secs(1)).await;
    tokio::task::yield_now().await;
    assert_eq!(releases.requests(URL), 2);
    cancel.cancel();
    task.await.unwrap();
    tokio::time::advance(REFRESH_INTERVAL * 2).await;
    assert_eq!(releases.requests(URL), 2);
}

#[tokio::test]
async fn a_slow_fetch_never_blocks_catalog_reads_and_cancels_promptly() {
    let dir = tempfile::tempdir().unwrap();
    let entered = Arc::new(tokio::sync::Notify::new());
    let signal = entered.clone();
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let server = tokio::spawn(async move {
        axum::serve(listener, axum::Router::new().route("/catalog", axum::routing::get(move || {
            let signal = signal.clone();
            async move {
                signal.notify_one();
                std::future::pending::<String>().await
            }
        }))).await.unwrap();
    });
    let (mut feed, published) = feed(dir.path(), &Releases::network());
    feed.url = format!("http://{address}/catalog");
    feed.client = Client::new(); // Loopback test only; production is HTTPS-only.
    let feed = Arc::new(feed);
    let cancel = CancellationToken::new();
    let task = tokio::spawn(feed.clone().run(cancel.clone()));
    tokio::time::timeout(Duration::from_secs(5), entered.notified()).await.unwrap();
    let reader = feed.clone();
    let current = tokio::time::timeout(Duration::from_secs(1), tokio::task::spawn_blocking(move || reader.current())).await.unwrap().unwrap();
    assert_eq!(current.1, Origin::Embedded);
    cancel.cancel();
    tokio::time::timeout(Duration::from_secs(1), task).await.unwrap().unwrap();
    assert!(published.lock().is_empty());
    assert!(!dir.path().join("claude-models/catalog.json").exists());
    server.abort();
    let _ = server.await;
}
