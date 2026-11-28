//! Consumer-visible security and byte behavior, not source or wiring assertions.
#[path = "../examples/ci_data_smoke.rs"]
mod smoke;

#[tokio::test]
async fn credential_canary() { smoke::credential_canary().await.unwrap(); }
#[tokio::test]
async fn bounded_50mb_log_ranges_tail_expiry_and_cancellation() { smoke::large_log().await.unwrap(); }
#[test]
fn artifact_limits() { smoke::artifact_limits().unwrap(); }
#[test]
fn cache_restart_cleans_abandoned_bytes_only() { smoke::cache_restart().unwrap(); }

#[test]
fn junit_suite_failures_and_partial_details_never_pass() {
    use noli_ui_api::ForgeCiReportOutcome;
    let inspect = |xml: &str| noli_forge::artifact_cache::parse_junit(xml.as_bytes(), "results.xml").unwrap().unwrap();
    let (items, complete) = inspect(r#"<testsuite tests="2" failures="1"><testcase name="ok"/></testsuite>"#);
    assert!(!complete);
    assert!(items.iter().any(|item| item.outcome == ForgeCiReportOutcome::Failed));
    let (items, complete) = inspect(r#"<testsuite tests="1" errors="1"><testcase name="ok"/><error message="teardown failed"/></testsuite>"#);
    assert!(complete);
    assert!(items.iter().any(|item| item.outcome == ForgeCiReportOutcome::Failed));
    let (items, complete) = inspect(r#"<testsuite tests="2"><testcase name="ok"/></testsuite>"#);
    assert!(!complete);
    assert_eq!(items.len(), 1);
    let (items, complete) = inspect(r#"<testsuite tests="1" failures="0" errors="0"><testcase name="ok"/></testsuite>"#);
    assert!(complete);
    assert_eq!(items[0].outcome, ForgeCiReportOutcome::Passed);
}

#[test]
fn junit_nested_aggregates_do_not_duplicate_missing_failures() {
    use noli_ui_api::ForgeCiReportOutcome;
    let xml = r#"<testsuites tests="2" failures="1"><testsuite tests="2" failures="1"><testcase name="ok"/></testsuite></testsuites>"#;
    let (items, complete) = noli_forge::artifact_cache::parse_junit(xml.as_bytes(), "results.xml").unwrap().unwrap();
    assert!(!complete);
    assert_eq!(items.iter().filter(|item| item.outcome == ForgeCiReportOutcome::Failed).count(), 1);
    let overflow = r#"<testsuites><testsuite tests="18446744073709551615"/><testsuite tests="1"/></testsuites>"#;
    assert!(noli_forge::artifact_cache::parse_junit(overflow.as_bytes(), "results.xml").is_err());
}

#[path = "ci_native.rs"]
mod provider_fixture;

#[test]
fn failed_cancelled_aborted_and_unavailable_downloads_defer_unlink() {
    use noli_forge::transport::download::{self, ByteSelection};
    use std::{sync::atomic::Ordering, time::Duration};
    use tokio_util::sync::CancellationToken;
    let runtime = tokio::runtime::Builder::new_current_thread().enable_all().max_blocking_threads(1).build().unwrap();
    runtime.block_on(async {
        let fixture = provider_fixture::Fixture::start(noli_ui_api::ForgeKind::Gitlab).await.unwrap();
        let client = fixture.client().unwrap();
        for case in ["provider_error", "cancel", "abort", "unavailable", "unpolled"] {
            let file = tokio::task::spawn_blocking(tempfile::NamedTempFile::new).await.unwrap().unwrap();
            let path = file.path().to_path_buf();
            let mut file = Some(file);
            let cancel = CancellationToken::new();
            let gate = if case == "unpolled" { None } else { Some(fixture.data.pause()) };
            fixture.data.status.store(if case == "provider_error" { 500 } else { 410 }, Ordering::SeqCst);
            let task = if case == "unpolled" { None } else {
                let client = client.clone(); let cancel = cancel.clone(); let file = file.take().unwrap();
                Some(tokio::spawn(async move { download::fetch(&client, "projects/71/jobs/803/trace".into(), ByteSelection::Tail { length: 64 }, file, &cancel).await }))
            };
            if let Some(gate) = &gate { tokio::time::timeout(Duration::from_secs(5), gate.entered.notified()).await.unwrap(); }
            let (entered, started) = tokio::sync::oneshot::channel();
            let (release, held) = std::sync::mpsc::channel();
            let blocker = tokio::task::spawn_blocking(move || {
                entered.send(()).unwrap();
                held.recv_timeout(Duration::from_secs(5)).unwrap();
            });
            started.await.unwrap();
            if let Some(task) = task {
                if case == "cancel" { cancel.cancel(); }
                if case == "abort" { task.abort(); }
                gate.unwrap().release.notify_one();
                let result = tokio::time::timeout(Duration::from_secs(2), task).await.unwrap();
                if case == "abort" { assert!(matches!(result, Err(error) if error.is_cancelled())); }
                else if case == "unavailable" {
                    let downloaded = result.unwrap().unwrap();
                    assert_eq!(downloaded.receipt.status, 410);
                    drop(downloaded);
                } else { assert!(result.unwrap().is_err()); }
            } else {
                // Ownership is acquired at the call, before the future's first poll.
                drop(download::fetch(&client, "projects/71/jobs/803/trace".into(), ByteSelection::Tail { length: 64 }, file.take().unwrap(), &cancel));
            }
            assert!(path.exists(), "{case} unlinked on the async worker while storage was blocked");
            release.send(()).unwrap(); blocker.await.unwrap();
            tokio::time::timeout(Duration::from_secs(5), async {
                while path.exists() { tokio::time::sleep(Duration::from_millis(5)).await; }
            }).await.unwrap();
        }
    });
}
