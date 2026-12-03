#![allow(clippy::expect_used, clippy::unwrap_used)]
#[allow(dead_code)]
mod support;

use std::fs;
use std::sync::Arc;
use std::time::{SystemTime, UNIX_EPOCH};

use base64::Engine;
use base64::engine::general_purpose::STANDARD;
use ed25519_dalek::{Signer, SigningKey};
use http::{Method, StatusCode};
use noli_gateway::benchmarks::{DEFAULT_FEED_URL, Feed, MAX_JITTER_MS, PUBLISHER_PUBLIC_KEY_HEX, REFRESH_INTERVAL_MS};
use noli_gateway::{Effort, ProviderFamily};
use rand::RngCore;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use tempfile::TempDir;
use tokio_util::sync::CancellationToken;

use support::mock_upstream::{MockUpstream, Reply};

const NOW: i64 = 1_750_000_000_000;
const BUNDLE: &[u8] = include_bytes!(env!("NOLI_BENCHMARK_BUNDLE_PATH"));
fn key() -> SigningKey {
    let mut seed = [0; 32]; rand::rngs::OsRng.fill_bytes(&mut seed); SigningKey::from_bytes(&seed)
}
fn public_key(key: &SigningKey) -> String { key.verifying_key().as_bytes().iter().map(|byte| format!("{byte:02x}")).collect() }
fn row() -> Value {
    json!({"id":"gpt-6-1-sol-medium","family":"gpt-6-1-sol","variant":"GPT 6.1 Sol (medium)","name":"GPT 6.1 Sol", "lab":"openai","labName":"OpenAI",
        "released":"2026-09-01","open":false,"effort":"medium","effortLabel":"Medium","effortOrder":30,"estimated":false,"deprecated":false,
        "intelligence":62.9,"cost":0.123456,"costTotal":123.456,"inputPrice":2,"outputPrice":10,"context":272000,
        "time":null,"speed":null,"tokens":null,"tokensTotal":null})
}
fn document() -> Value { json!({"models":[row()]}) }
fn signed(key: &SigningKey, mut document: Value) -> Value {
    // All fixture object keys are ASCII non-index keys, so JCS reproduces the
    // publisher's recursive sorted-key JSON.stringify payload exactly.
    let payload = serde_jcs::to_vec(&document).unwrap();
    document["signature"] = json!({"algorithm":"Ed25519","value":STANDARD.encode(key.sign(&payload).to_bytes())}); document
}
fn queue(upstream: &MockUpstream, key: &SigningKey, document: &Value, etag: &str) {
    upstream.push(Method::GET, "/models.json", Reply::json(StatusCode::OK, &signed(key, document.clone()))
        .header("etag", etag).header("last-modified", "Sun, 15 Jun 2025 15:06:40 GMT"));
}
fn cache_path(root: &TempDir) -> std::path::PathBuf {
    fs::read_dir(root.path().join("benchmarks")).unwrap().map(|entry| entry.unwrap().path())
        .find(|path| path.extension().is_some_and(|extension| extension == "json")).unwrap()
}
fn default_cache_path(root: &TempDir) -> std::path::PathBuf {
    let mut binding = Sha256::new(); binding.update(DEFAULT_FEED_URL.as_bytes()); binding.update([0]);
    let key: Vec<u8> = PUBLISHER_PUBLIC_KEY_HEX.as_bytes().chunks_exact(2).map(|pair| u8::from_str_radix(std::str::from_utf8(pair).unwrap(), 16).unwrap()).collect();
    binding.update(key);
    root.path().join("benchmarks").join(format!("{:x}.json", binding.finalize()))
}

#[tokio::test]
async fn signed_refresh_restart_offline_and_conditional_requests_persist_304_freshness() {
    let upstream = MockUpstream::start().await; let root = TempDir::new().unwrap(); let key = key();
    let url = format!("{}/models.json", upstream.base_url());
    let feed = Feed::new(root.path(), &url, &public_key(&key)).unwrap(); assert!(feed.snapshot().is_none());
    queue(&upstream, &key, &document(), "\"first\""); feed.refresh(NOW).await.unwrap();
    let current = feed.snapshot().unwrap();
    assert!(current.snapshot_id.starts_with("sha256-")); assert!(current.published_ms.is_none());
    assert_eq!(current.records[0].id, "gpt-6-1-sol-medium"); assert_eq!(current.records[0].family, ProviderFamily::OpenAi);
    assert_eq!(current.records[0].upstream_models, ["gpt-6-1-sol", "gpt-6.1-sol"]); assert_eq!(current.records[0].effort, Some(Effort::Medium));
    assert_eq!(current.records[0].intelligence_milli, 62_900); assert_eq!(current.records[0].cost_per_task_micros, 123_456);
    let first_cache = fs::read(cache_path(&root)).unwrap();
    upstream.push(Method::GET, "/models.json", Reply::bytes(StatusCode::NOT_MODIFIED, "application/json", Vec::new()));
    feed.refresh(NOW + 1000).await.unwrap(); assert!(Arc::ptr_eq(&current, &feed.snapshot().unwrap()));
    assert_ne!(fs::read(cache_path(&root)).unwrap(), first_cache);
    assert_eq!(feed.boundary_at(NOW + 1000).1.checked_ms, Some(NOW + 1000));
    assert_eq!(feed.boundary_at(NOW + 1000).1.status, "verified_not_modified");
    let requests = upstream.requests(); assert!(!requests[0].headers.contains_key("if-none-match"));
    assert_eq!(requests[1].headers["if-none-match"], "\"first\"");
    assert_eq!(requests[1].headers["if-modified-since"], "Sun, 15 Jun 2025 15:06:40 GMT");
    drop(feed);
    let restarted = Feed::new(root.path(), &url, &public_key(&key)).unwrap();
    assert_eq!(restarted.snapshot().unwrap().digest, current.digest);
    let status = restarted.boundary_at(NOW + 2000).1; assert_eq!(status.origin, "cache"); assert_eq!(status.checked_ms, Some(NOW + 1000)); assert!(!status.stale);
    assert!(!restarted.refresh_due(NOW + 2000).await.unwrap()); assert_eq!(upstream.requests().len(), 2);
    upstream.push(Method::GET, "/models.json", Reply::json(StatusCode::SERVICE_UNAVAILABLE, &json!({})));
    assert!(restarted.refresh(NOW + 3000).await.is_err()); assert_eq!(restarted.snapshot().unwrap().digest, current.digest);
    assert_eq!(restarted.boundary_at(NOW + 3000).1.checked_ms, Some(NOW + 1000));
}

#[tokio::test]
async fn signature_mismatch_tampered_and_corrupt_refresh_keep_exact_last_good() {
    let upstream = MockUpstream::start().await; let root = TempDir::new().unwrap(); let key = key();
    let feed = Feed::new(root.path(), &format!("{}/models.json", upstream.base_url()), &public_key(&key)).unwrap();
    queue(&upstream, &key, &document(), "\"good\""); feed.refresh(NOW).await.unwrap();
    let digest = feed.snapshot().unwrap().digest.clone(); let cache = fs::read(cache_path(&root)).unwrap();
    queue(&upstream, &self::key(), &document(), "\"bad\""); assert!(feed.refresh(NOW + 1000).await.is_err());
    let mut tampered = signed(&key, document()); tampered["models"][0]["cost"] = json!(0.000001);
    upstream.push(Method::GET, "/models.json", Reply::json(StatusCode::OK, &tampered)); assert!(feed.refresh(NOW + 2000).await.is_err());
    upstream.push(Method::GET, "/models.json", Reply::bytes(StatusCode::OK, "application/json", b"{not json".as_slice())); assert!(feed.refresh(NOW + 3000).await.is_err());
    assert_eq!(feed.snapshot().unwrap().digest, digest); assert_eq!(fs::read(cache_path(&root)).unwrap(), cache);
    // No authenticated date/revision exists. Valid changed data is not rejected
    // merely because a consumer guesses chronological ordering from fetch times.
    let mut next = document(); next["models"][0]["cost"] = json!(0.234567);
    queue(&upstream, &key, &next, "\"next\""); feed.refresh(NOW + 4000).await.unwrap();
    assert_ne!(feed.snapshot().unwrap().digest, digest);
}

#[tokio::test]
async fn authenticated_schema_numeric_identity_and_duplicate_bounds_are_required() {
    let upstream = MockUpstream::start().await; let root = TempDir::new().unwrap(); let key = key();
    let feed = Feed::new(root.path(), &format!("{}/models.json", upstream.base_url()), &public_key(&key)).unwrap();
    let base = document(); let mut invalid = Vec::new();
    for (field, metric) in [("intelligence", json!(-1)), ("intelligence", json!(1001)), ("cost", json!(1_000_001)), ("cost", json!("0.2")), ("effortOrder", Value::Null), ("context", json!(-1)), ("estimated", json!(0))] {
        let mut value = base.clone(); value["models"][0][field] = metric; invalid.push(value);
    }
    let mut value = base.clone(); value["models"][0].as_object_mut().unwrap().remove("cost"); invalid.push(value);
    let mut value = base.clone(); value["models"][0].as_object_mut().unwrap().remove("effort"); invalid.push(value);
    let mut value = base.clone(); value["models"] = json!([row(), row()]); invalid.push(value);
    let mut value = base.clone(); value["models"] = json!([]); invalid.push(value);
    let mut value = base.clone(); value["published_ms"] = json!(NOW); invalid.push(value);
    let mut value = base.clone(); value["models"] = json!(vec![row(); 2049]); invalid.push(value);
    for value in invalid { queue(&upstream, &key, &value, "\"invalid\""); assert!(feed.refresh(NOW).await.is_err()); assert!(feed.snapshot().is_none()); }
    let signed = serde_json::to_string(&signed(&key, document())).unwrap();
    let duplicated = signed.replacen("\"cost\":", "\"cost\":0,\"cost\":", 1);
    upstream.push(Method::GET, "/models.json", Reply::bytes(StatusCode::OK, "application/json", duplicated.into_bytes())); assert!(feed.refresh(NOW).await.is_err());
    queue(&upstream, &key, &base, "\"valid\""); feed.refresh(NOW).await.unwrap(); assert_eq!(feed.snapshot().unwrap().records.len(), 1);
}

#[tokio::test]
async fn null_estimated_deprecated_default_and_unknown_rows_are_retained_not_measured() {
    let upstream = MockUpstream::start().await; let root = TempDir::new().unwrap(); let key = key();
    let feed = Feed::new(root.path(), &format!("{}/models.json", upstream.base_url()), &public_key(&key)).unwrap();
    for (field, value, reason) in [("cost", Value::Null, "missing_measurement"), ("intelligence", Value::Null, "missing_measurement"),
        ("estimated", json!(true), "estimated_measurement"), ("deprecated", json!(true), "deprecated"),
        ("effort", json!("default"), "unsupported_or_ambiguous_effort"), ("effort", json!("max"), "unsupported_or_ambiguous_effort"),
        ("lab", json!("mistral"), "unmapped_exact_identity"), ("family", json!("not an identifier"), "unmapped_exact_identity")] {
        let mut payload = document(); payload["models"][0][field] = value;
        payload["models"][0]["unknownPublisherField"] = json!({"future":"preserved"});
        queue(&upstream, &key, &payload, "\"next\""); feed.refresh(NOW).await.unwrap();
        let snapshot = feed.snapshot().unwrap(); assert!(snapshot.records.is_empty()); assert_eq!(snapshot.exclusions[0].reason, reason);
        assert_eq!(snapshot.original_models[0]["unknownPublisherField"]["future"], "preserved");
    }
    let mut payload = document(); payload["models"][0]["intelligence"] = json!(0); payload["models"][0]["cost"] = json!(0);
    queue(&upstream, &key, &payload, "\"zero\""); feed.refresh(NOW).await.unwrap();
    assert_eq!(feed.snapshot().unwrap().records[0].cost_per_task_micros, 0);
    let mut plain = row(); plain["id"] = json!("gpt-6-luna-non-reasoning"); plain["family"] = json!("gpt-6-luna"); plain["effort"] = json!("none");
    queue(&upstream, &key, &json!({"models":[plain]}), "\"off\""); feed.refresh(NOW).await.unwrap(); assert_eq!(feed.snapshot().unwrap().records[0].effort, None);
}

#[tokio::test]
async fn restart_revalidates_exact_cache_signature_and_binds_url_and_key() {
    let upstream = MockUpstream::start().await; let root = TempDir::new().unwrap(); let key = key(); let url = format!("{}/models.json", upstream.base_url());
    let feed = Feed::new(root.path(), &url, &public_key(&key)).unwrap(); queue(&upstream, &key, &document(), "\"good\""); feed.refresh(NOW).await.unwrap();
    let path = cache_path(&root); let bytes = fs::read(&path).unwrap();
    assert!(Feed::new(root.path(), &format!("{url}.different"), &public_key(&key)).unwrap().snapshot().is_none());
    assert!(Feed::new(root.path(), &url, &public_key(&self::key())).unwrap().snapshot().is_none());
    let mut cache: Value = serde_json::from_slice(&bytes).unwrap(); cache["document"] = json!(serde_json::to_string(&signed(&key, document())).unwrap().replace("0.123456", "0.000001"));
    fs::write(&path, serde_json::to_vec(&cache).unwrap()).unwrap(); assert!(Feed::new(root.path(), &url, &public_key(&key)).unwrap().snapshot().is_none());
    let mut cache: Value = serde_json::from_slice(&bytes).unwrap(); cache["url"] = json!("https://wrong.example/models.json");
    fs::write(&path, serde_json::to_vec(&cache).unwrap()).unwrap(); assert!(Feed::new(root.path(), &url, &public_key(&key)).unwrap().snapshot().is_none());
    fs::write(&path, bytes).unwrap(); assert_eq!(Feed::new(root.path(), &url, &public_key(&key)).unwrap().snapshot().unwrap().digest, feed.snapshot().unwrap().digest);
}

#[tokio::test]
async fn eight_hour_due_checks_are_bounded_and_concurrent_startup_is_single_flight() {
    let upstream = MockUpstream::start().await; let root = TempDir::new().unwrap(); let key = key();
    let feed = Arc::new(Feed::new(root.path(), &format!("{}/models.json", upstream.base_url()), &public_key(&key)).unwrap());
    queue(&upstream, &key, &document(), "\"first\"");
    let (a, b) = tokio::join!(feed.refresh_due(NOW), feed.refresh_due(NOW)); assert_eq!([a.unwrap(), b.unwrap()].iter().filter(|value| **value).count(), 1);
    assert_eq!(upstream.requests().len(), 1);
    let next = feed.next_refresh_ms(); assert!(next >= NOW + REFRESH_INTERVAL_MS); assert!(next <= NOW + REFRESH_INTERVAL_MS + MAX_JITTER_MS);
    assert!(!feed.refresh_due(next - 1).await.unwrap());
    upstream.push(Method::GET, "/models.json", Reply::bytes(StatusCode::NOT_MODIFIED, "application/json", Vec::new())); assert!(feed.refresh_due(next).await.unwrap());
    assert_eq!(feed.boundary_at(next).1.checked_ms, Some(next));
}

#[tokio::test]
async fn body_redirect_bounds_and_unrequested_not_modified_are_rejected() {
    let upstream = MockUpstream::start().await; let root = TempDir::new().unwrap(); let key = key();
    let feed = Feed::new(root.path(), &format!("{}/models.json", upstream.base_url()), &public_key(&key)).unwrap();
    upstream.push(Method::GET, "/models.json", Reply::bytes(StatusCode::NOT_MODIFIED, "application/json", Vec::new())); assert!(feed.refresh(NOW).await.is_err());
    upstream.push(Method::GET, "/models.json", Reply::bytes(StatusCode::OK, "application/json", vec![b'x'; 2 * 1024 * 1024 + 1])); assert!(feed.refresh(NOW).await.is_err());
    upstream.push(Method::GET, "/models.json", Reply::bytes(StatusCode::FOUND, "application/json", Vec::new()).header("location", "http://192.0.2.1/models.json")); assert!(feed.refresh(NOW).await.is_err());
    assert_eq!(upstream.requests().len(), 3); assert!(feed.snapshot().is_none());
}

#[test]
fn configuration_rejects_insecure_targets_and_weak_or_missing_identity() {
    let root = TempDir::new().unwrap(); let public = public_key(&key());
    for url in ["http://example.com/feed", "http://localhost/feed", "https://user:password@example.com/feed", "https://example.com/feed?token=unused", "file:///tmp/feed", "https://example.com/feed#fragment"] { assert!(Feed::new(root.path(), url, &public).is_err()); }
    assert!(Feed::new(root.path(), "https://example.com/feed", "").is_err()); assert!(Feed::new(root.path(), "https://example.com/feed", &"00".repeat(32)).is_err());
    assert!(Feed::new(root.path(), "http://[::1]:12345/feed", &public).is_ok());
}

#[tokio::test]
async fn background_run_cancels_without_startup_requests() {
    let root = TempDir::new().unwrap(); let feed = Arc::new(Feed::from_env(root.path()).unwrap());
    assert!(!feed.snapshot().unwrap().records.is_empty());
    let cancel = CancellationToken::new(); cancel.cancel(); feed.run(cancel).await;
    assert!(!root.path().join("benchmarks").exists());
}

#[test]
fn build_selected_offline_baseline_verifies_with_no_environment_or_cache() {
    // Release preparation may select a newer signed document than the repository pin.
    let document: Value = serde_json::from_slice(BUNDLE).unwrap();
    let root = TempDir::new().unwrap(); let feed = Feed::from_env(root.path()).unwrap(); let (snapshot, status) = feed.boundary_at(NOW);
    let snapshot = snapshot.unwrap(); assert_eq!(status.origin, "bundled"); assert_eq!(status.status, "verified_bundled"); assert!(status.stale);
    assert_eq!(status.checked_ms, None); assert_eq!(status.published_ms, None);
    assert_eq!(&snapshot.original_models, document["models"].as_array().unwrap());
    assert_eq!(snapshot.records.len() + snapshot.exclusions.len(), snapshot.original_models.len());
    assert!(snapshot.records.iter().all(|row| !row.estimated && !row.deprecated));
    assert_eq!(snapshot.digest, format!("{:x}", Sha256::digest(BUNDLE)));
    assert_eq!(snapshot.digest, env!("NOLI_BENCHMARK_BUNDLE_SHA256"));
    assert_eq!(snapshot.snapshot_id, format!("sha256-{}", snapshot.digest));
    // Upstream retires models (gpt-6.1-sol is now deprecated), so check a current one from this document.
    let medium = document["models"].as_array().unwrap().iter()
        .find(|model| model["effort"] == "medium" && model["deprecated"] != true && model["estimated"] != true
            && model["family"].as_str().is_some_and(|family| family.starts_with("gpt-")))
        .expect("a current GPT medium-effort benchmark");
    let row = snapshot.records.iter().find(|row| row.id == medium["id"].as_str().unwrap()).expect("its record");
    assert_eq!(row.effort, Some(Effort::Medium));
    assert!(row.upstream_models.iter().any(|model| model == medium["family"].as_str().unwrap()), "{:?}", row.upstream_models);
    // Estimated measurements are excluded, never kept; deprecation takes precedence as the recorded reason.
    let excluded: std::collections::BTreeMap<_, _> = snapshot.exclusions.iter().map(|row| (row.id.as_str(), row)).collect();
    for model in snapshot.original_models.iter().filter(|model| model["estimated"] == true) {
        let row = excluded[model["id"].as_str().unwrap()]; assert!(row.estimated);
        assert_eq!(row.reason, if model["deprecated"] == true { "deprecated" } else { "estimated_measurement" });
    }
    assert!(snapshot.exclusions.iter().filter(|row| row.reason == "estimated_measurement").all(|row| row.estimated && !row.deprecated));
    assert!(!root.path().join("benchmarks").exists());
}

#[test]
fn corrupt_default_cache_falls_back_and_valid_cache_keeps_checked_freshness() {
    let root = TempDir::new().unwrap();
    let path = default_cache_path(&root);
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(&path, b"{invalid").unwrap();
    assert_eq!(
        Feed::from_env(root.path()).unwrap().status().origin,
        "bundled"
    );
    let checked = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_millis() as i64;
    let cache = json!({"version":1,"url":DEFAULT_FEED_URL,"public_key":PUBLISHER_PUBLIC_KEY_HEX,"document":std::str::from_utf8(BUNDLE).unwrap(),"etag":"\"real\"","last_modified":null,"checked_ms":checked});
    fs::write(&path, serde_json::to_vec(&cache).unwrap()).unwrap();
    let feed = Feed::from_env(root.path()).unwrap(); let status = feed.boundary_at(checked + 1000).1;
    assert_eq!(status.origin, "cache"); assert_eq!(status.checked_ms, Some(checked)); assert!(!status.stale); assert!(!feed.is_due(checked + 1000));
    let mut document: Value = serde_json::from_slice(BUNDLE).unwrap();
    let estimated = document["models"][0]["estimated"].as_bool().unwrap(); document["models"][0]["estimated"] = json!(!estimated);
    let mut corrupt = cache; corrupt["document"] = json!(serde_json::to_string(&document).unwrap());
    fs::write(&path, serde_json::to_vec(&corrupt).unwrap()).unwrap(); assert_eq!(Feed::from_env(root.path()).unwrap().status().origin, "bundled");
}

#[tokio::test]
async fn disk_commit_failure_never_replaces_memory_or_last_good() {
    let upstream = MockUpstream::start().await; let root = TempDir::new().unwrap(); let key = key();
    let feed = Feed::new(root.path(), &format!("{}/models.json", upstream.base_url()), &public_key(&key)).unwrap();
    queue(&upstream, &key, &document(), "\"good\""); feed.refresh(NOW).await.unwrap();
    let digest = feed.snapshot().unwrap().digest.clone(); let path = cache_path(&root); let bytes = fs::read(&path).unwrap();
    fs::remove_file(&path).unwrap(); fs::create_dir(&path).unwrap();
    let mut changed = document(); changed["models"][0]["cost"] = json!(0.54321); queue(&upstream, &key, &changed, "\"bad\"");
    assert!(feed.refresh(NOW + 1000).await.is_err()); assert_eq!(feed.snapshot().unwrap().digest, digest); assert_eq!(feed.boundary_at(NOW + 1000).1.checked_ms, Some(NOW));
    fs::remove_dir(&path).unwrap(); fs::write(&path, bytes).unwrap();
}

#[tokio::test]
async fn streaming_oversize_and_interrupted_refresh_do_not_poison_last_good() {
    let upstream = MockUpstream::start().await; let root = TempDir::new().unwrap(); let key = key();
    let feed = Feed::new(root.path(), &format!("{}/models.json", upstream.base_url()), &public_key(&key)).unwrap();
    queue(&upstream, &key, &document(), "\"good\""); feed.refresh(NOW).await.unwrap();
    let digest = feed.snapshot().unwrap().digest.clone(); let cache = fs::read(cache_path(&root)).unwrap();
    upstream.push(Method::GET, "/models.json", Reply::chunked("application/json", [
        bytes::Bytes::from(vec![b'x'; 1024 * 1024]), bytes::Bytes::from(vec![b'x'; 1024 * 1024]), bytes::Bytes::from_static(b"x"),
    ]));
    assert!(feed.refresh(NOW + 1000).await.is_err());
    upstream.push(Method::GET, "/models.json", Reply::chunked("application/json", [
        bytes::Bytes::from_static(b"{\"models\":"), bytes::Bytes::from_static(b"never sent"),
    ]).cut_after(1));
    assert!(feed.refresh(NOW + 2000).await.is_err());
    assert_eq!(feed.snapshot().unwrap().digest, digest); assert_eq!(fs::read(cache_path(&root)).unwrap(), cache);
}

#[tokio::test]
async fn failed_initial_cache_write_never_exposes_an_undurable_snapshot() {
    let upstream = MockUpstream::start().await; let root = TempDir::new().unwrap(); let key = key();
    let feed = Feed::new(root.path(), &format!("{}/models.json", upstream.base_url()), &public_key(&key)).unwrap();
    fs::write(root.path().join("benchmarks"), b"blocking regular file").unwrap();
    queue(&upstream, &key, &document(), "\"new\""); assert!(feed.refresh(NOW).await.is_err()); assert!(feed.snapshot().is_none());
}

#[tokio::test]
async fn javascript_signed_utf16_index_keys_and_precise_numbers_verify_in_rust() {
    // Signed by node:crypto using the publisher's actual JS algorithm during
    // fixture creation. Only the public key is retained, never its signing key.
    let upstream = MockUpstream::start().await; let root = TempDir::new().unwrap();
    let key = include_str!("../src/benchmarks/fixtures/canonical.public.hex").trim();
    let feed = Feed::new(root.path(), &format!("{}/models.json", upstream.base_url()), key).unwrap();
    upstream.push(Method::GET, "/models.json", Reply::bytes(StatusCode::OK, "application/json", include_bytes!("../src/benchmarks/fixtures/canonical.json").as_slice()));
    feed.refresh(NOW).await.unwrap();
    let snapshot = feed.snapshot().unwrap(); assert_eq!(snapshot.records[0].cost_per_task_micros, 139_724);
    assert_eq!(snapshot.original_models[0]["unknown"]["precise"], json!(0.13972397093498629));
}

#[tokio::test]
async fn exact_distinct_measured_efforts_do_not_expand_into_other_configurations() {
    let upstream = MockUpstream::start().await; let root = TempDir::new().unwrap(); let key = key();
    let feed = Feed::new(root.path(), &format!("{}/models.json", upstream.base_url()), &public_key(&key)).unwrap();
    let mut high = row(); high["id"] = json!("gpt-6-1-sol-high"); high["effort"] = json!("high"); high["cost"] = json!(0.2);
    let mut off = row(); off["id"] = json!("gpt-6-luna-non-reasoning"); off["family"] = json!("gpt-6-luna"); off["effort"] = json!("none");
    queue(&upstream, &key, &json!({"models":[row(), high, off]}), "\"pairs\""); feed.refresh(NOW).await.unwrap();
    let snapshot = feed.snapshot().unwrap(); assert_eq!(snapshot.records.len(), 3);
    let sol: Vec<_> = snapshot.records.iter().filter(|record| record.upstream_models.iter().any(|model| model == "gpt-6.1-sol")).map(|record| record.effort).collect();
    assert!(sol.contains(&Some(Effort::Medium))); assert!(sol.contains(&Some(Effort::High))); assert!(!sol.contains(&Some(Effort::Low)));
    assert!(snapshot.records.iter().any(|record| record.upstream_models == ["gpt-6-luna"] && record.effort.is_none()));
}

#[tokio::test]
async fn new_feed_models_match_provider_ids_without_a_hand_written_mapping() {
    // Regression for #363: a model first published after this build still reaches Auto.
    let upstream = MockUpstream::start().await; let root = TempDir::new().unwrap(); let key = key();
    let feed = Feed::new(root.path(), &format!("{}/models.json", upstream.base_url()), &public_key(&key)).unwrap();
    let mut terra = row(); terra["id"] = json!("gpt-6-1-terra-high"); terra["family"] = json!("gpt-6-1-terra"); terra["effort"] = json!("high");
    let mut off = row(); off["id"] = json!("gpt-6-1-terra-non-reasoning"); off["family"] = json!("gpt-6-1-terra"); off["effort"] = json!("none");
    let mut max = row(); max["id"] = json!("gpt-6-1-terra"); max["family"] = json!("gpt-6-1-terra"); max["effort"] = json!("max");
    let mut claude = row(); claude["id"] = json!("claude-nova-6-2-low"); claude["family"] = json!("claude-nova-6-2"); claude["lab"] = json!("anthropic"); claude["effort"] = json!("low");
    let mut gemini = row(); gemini["id"] = json!("gemini-5-1-pro-xhigh"); gemini["family"] = json!("gemini-5-1-pro"); gemini["lab"] = json!("google"); gemini["effort"] = json!("xhigh");
    let mut other = row(); other["id"] = json!("mistral-large-4"); other["family"] = json!("mistral-large-4"); other["lab"] = json!("mistral");
    queue(&upstream, &key, &json!({"models":[terra, off, max, claude, gemini, other]}), "\"new\""); feed.refresh(NOW).await.unwrap();
    let snapshot = feed.snapshot().unwrap();
    let record = |id: &str| snapshot.records.iter().find(|record| record.id == id).unwrap();
    assert_eq!((record("gpt-6-1-terra-high").family, record("gpt-6-1-terra-high").effort), (ProviderFamily::OpenAi, Some(Effort::High)));
    assert!(record("gpt-6-1-terra-high").upstream_models.iter().any(|model| model == "gpt-6.1-terra"));
    assert_eq!(record("gpt-6-1-terra-non-reasoning").effort, None);
    assert!(record("claude-nova-6-2-low").family == ProviderFamily::Anthropic && record("claude-nova-6-2-low").upstream_models.iter().any(|model| model == "claude-nova-6-2"));
    assert!(record("gemini-5-1-pro-xhigh").family == ProviderFamily::Gemini && record("gemini-5-1-pro-xhigh").upstream_models.iter().any(|model| model == "gemini-5.1-pro"));
    assert_eq!(snapshot.records.len(), 4);
    // Efforts are never guessed and labs without a first-party provider stay excluded, with their reason.
    let reason = |id: &str| snapshot.exclusions.iter().find(|row| row.id == id).unwrap();
    assert_eq!(reason("gpt-6-1-terra").reason, "unsupported_or_ambiguous_effort"); assert_eq!(reason("gpt-6-1-terra").family, Some(ProviderFamily::OpenAi));
    assert_eq!(reason("mistral-large-4").reason, "unmapped_exact_identity"); assert_eq!(reason("mistral-large-4").family, None);
}
