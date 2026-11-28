#![allow(clippy::unwrap_used, clippy::expect_used)]
#[allow(dead_code)]
mod support;
use std::sync::Arc;
use noli_gateway::{ledger::store::GatewayStore, pricing::feed::{Feed, REFRESH_MS}};
use support::mock_upstream::{MockUpstream, Reply};
use http::{Method, StatusCode};
use serde_json::json;

#[tokio::test]
async fn unchanged_feed_revalidation_writes_only_at_durable_freshness_boundary() {
    let upstream = MockUpstream::start().await;
    let dir = tempfile::tempdir().unwrap();
    let store = Arc::new(GatewayStore::open(dir.path()).unwrap());
    let url = format!("{}/prices", upstream.base_url());
    upstream.push(Method::GET, "/prices", Reply::json(StatusCode::OK, &json!({"openai":{"models":{"model":{"cost":{"input":1,"output":2}}}}})).header("etag", "\"v1\""));
    let feed = Feed::new(store.clone(), url.clone(), 0).unwrap();
    assert!(!feed.refresh(100).await.stale);
    let revision = store.revision();
    for at in [200, 300, REFRESH_MS] {
        upstream.push(Method::GET, "/prices", Reply::bytes(StatusCode::NOT_MODIFIED, "application/json", vec![]));
        assert!(!feed.refresh(at).await.stale);
        assert_eq!(feed.snapshot(at).unwrap().fetched_ms, Some(at));
        assert_eq!(store.revision(), revision);
    }
    upstream.push(Method::GET, "/prices", Reply::bytes(StatusCode::NOT_MODIFIED, "application/json", vec![]));
    let at = REFRESH_MS + 100;
    assert!(!feed.refresh(at).await.stale);
    assert_eq!(store.revision(), revision + 1);
    drop(feed);
    let restarted = Feed::new(store, url, at + 1).unwrap();
    assert!(!restarted.status(at + 1).stale);
    assert_eq!(restarted.status(at + 1).updated_ms, Some(at));
}
