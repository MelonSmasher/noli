#![allow(clippy::unwrap_used)]

use std::{io::{BufRead, BufReader, Write}, net::{TcpListener, TcpStream}, sync::{atomic::{AtomicUsize, Ordering}, mpsc}};

use base64::{Engine, engine::general_purpose::STANDARD};
use minisign::{KeyPair, sign};
use noli_update_manifest::{Feed, Platform, PUBLIC_KEY, Target, VerifiedOffer};
use sha2::{Digest, Sha256};

use super::*;

const TARGET: Target = Target::LinuxX86_64AppImage;

fn journal(path: &std::path::Path) -> Journal { Journal::new(&channel::Install::appimage(path.to_owned()), None).unwrap() }

fn server(count: usize, mut reply: impl FnMut(&str, TcpStream) + Send + 'static) -> Feed {
    let listener = TcpListener::bind(("127.0.0.1", 0)).unwrap();
    let origin = format!("http://{}", listener.local_addr().unwrap());
    std::thread::spawn(move || {
        for _ in 0..count {
            let (socket, _) = listener.accept().unwrap();
            let mut reader = BufReader::new(&socket);
            let mut request = String::new();
            reader.read_line(&mut request).unwrap();
            let path = request.split_whitespace().nth(1).unwrap();
            let mut user_agent = false;
            loop {
                let mut header = String::new();
                if reader.read_line(&mut header).unwrap() == 0 || header == "\r\n" { break; }
                assert!(!header.to_ascii_lowercase().starts_with("authorization:"));
                user_agent |= header == "user-agent: Noli/1.0.0\r\n";
            }
            assert!(user_agent);
            reply(path, socket);
        }
    });
    Feed { api_base: format!("{origin}/api"), web_base: format!("{origin}/web") }
}

fn current() -> Version { Version::new(1, 0, 0) }
fn latest() -> Version { Version::new(2, 0, 0) }

fn offer(id: &str) -> Arc<Offer> {
    Arc::new(Offer { view: OfferView { id: id.into(), version: latest().to_string(), tag: "v2.0.0".into(), release_url: "https://github.com".into(), published_ms: None, self_install: true },
        payload: None, manifest_url: None, version: latest() })
}

#[test]
fn check_before_scheduler_start_is_unavailable() {
    let updater = Updater::new(current());
    let mut state = updater.state.lock();
    assert_eq!(state.request_check(false).unwrap_err().code, "desktop_update.check_unavailable");
    assert!(!state.view.checking);
}

#[tokio::test]
async fn blocked_download_does_not_block_acceptance_or_admit_twice_and_quit_cancels() {
    let root = tempfile::tempdir().unwrap();
    let (requested, arrived) = tokio::sync::oneshot::channel();
    let (release, response) = mpsc::sync_channel(1);
    let mut requested = Some(requested);
    let feed = server(1, move |_, mut socket| {
        requested.take().unwrap().send(()).unwrap();
        response.recv_timeout(Duration::from_secs(5)).unwrap();
        let _ = socket.write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 4\r\n\r\nfile");
    });
    let url = feed.asset_url("v2.0.0", "payload");
    let discovery = Discovery::qualification(&current(), feed, PUBLIC_KEY.into()).unwrap();
    let updater = Updater::new(current());
    let mut cancel = {
        let mut state = updater.state.lock();
        state.offer = Some(offer("original"));
        assert_eq!(state.admit("original", false).err().unwrap().code, "desktop_update.unresolved_attempt");
        state.unresolved = false;
        assert_eq!(state.admit("old", false).err().unwrap().code, "desktop_update.offer_changed");
        state.admit("original", false).unwrap().unwrap().1
    };
    let stage = journal(&root.path().join("app")).lock().unwrap().stage().unwrap();
    let download = tokio::spawn(async move {
        tokio::select! { _ = cancel.changed() => true, _ = install::download(&discovery, &url, 4, &stage, |_| {}) => false }
    });
    tokio::time::timeout(Duration::from_secs(3), arrived).await.unwrap().unwrap();
    {
        let mut state = updater.state.lock();
        assert_eq!(state.view.operation.as_ref().unwrap().offer_id, "original");
        assert!(state.admit("original", false).unwrap().is_none());
        assert!(state.cancel_staging());
        assert!(state.view.operation.is_none());
    }
    assert!(tokio::time::timeout(Duration::from_secs(1), download).await.unwrap().unwrap());
    release.send(()).unwrap();
}

#[tokio::test]
async fn discovery_only_reads_metadata_and_check_waits_idle_until_notified() {
    let temp = tempfile::tempdir().unwrap();
    let path = temp.path().join("Noli.AppImage");
    let channel = InstallChannel::SelfInstall { install: channel::Install::appimage(path.clone()), requires_admin: false };
    let journal = journal(&path);
    journal.clean_staging().unwrap();
    assert!(journal.read().unwrap().is_none());
    let (tx, rx) = mpsc::channel::<(String, String)>();
    let mut first = None;
    let requests = Arc::new(AtomicUsize::new(0));
    let counter = requests.clone();
    let feed = server(2, move |path, mut socket| {
        let (release, manifest) = first.get_or_insert_with(|| rx.recv().unwrap());
        counter.fetch_add(1, Ordering::Relaxed);
        let data = if path.ends_with("/latest") { release } else { assert!(path.ends_with("/noli-updater.json")); manifest };
        write!(socket, "HTTP/1.1 200 OK\r\nConnection: close\r\nContent-Length: {}\r\n\r\n{}", data.len(), data).unwrap();
    });
    let name = TARGET.asset_name(&latest());
    let tag = "v2.0.0";
    let url = feed.asset_url(tag, &name);
    let manifest = serde_json::json!({"version":"2.0.0", "pub_date":"2026-12-02T00:00:00Z", "notes":"", "platforms": {
        TARGET.key(): {"name":name, "url":url, "size":64, "sha256":"a".repeat(64), "signature":"YQ=="}
    }, "noli":{"schema":1,"repository":noli_update_manifest::REPOSITORY,"tag":tag,"channel":"stable"} }).to_string();
    let release = serde_json::json!({"tag_name":tag,"draft":false,"prerelease":false,"html_url":feed.release_url(tag),"published_at":"2026-12-02T00:00:00Z",
        "assets":[{"name":"noli-updater.json","size":manifest.len(),"state":"uploaded","browser_download_url":feed.asset_url(tag,"noli-updater.json")},
        {"name":name,"size":64,"state":"uploaded","browser_download_url":url}] }).to_string();
    tx.send((release, manifest)).unwrap();
    let discovery = Discovery::qualification(&current(), feed, PUBLIC_KEY.into()).unwrap();
    let (stop, mut stopped) = watch::channel(false);
    let check = Notify::new();
    let deadline = tokio::time::Instant::now() + discovery::CADENCE;
    let worker = async {
        assert!(wait_for_check(&check, &mut stopped, deadline).await);
        assert!(discovery.discover(&current(), Some(TARGET), &channel).await.unwrap().unwrap().view.self_install);
        assert!(!wait_for_check(&check, &mut stopped, deadline).await);
    };
    let drive = async {
        tokio::time::sleep(Duration::from_millis(20)).await;
        assert_eq!(requests.load(Ordering::Relaxed), 0);
        check.notify_one();
        tokio::time::timeout(Duration::from_secs(3), async {
            while requests.load(Ordering::Relaxed) != 2 { tokio::time::sleep(Duration::from_millis(5)).await; }
        }).await.unwrap();
        tokio::time::sleep(Duration::from_millis(20)).await;
        stop.send_replace(true);
    };
    tokio::join!(worker, drive);
    assert_eq!(temp.path().read_dir().unwrap().count(), 0);
}

#[tokio::test]
async fn rate_limit_offline_redirects_and_chunked_limits_are_actionable() {
    let feed = server(3, |path, mut socket| {
        let data: &[u8] = match path {
            "/limited" => b"HTTP/1.1 403 Forbidden\r\nRetry-After: 3600\r\nContent-Length: 0\r\n\r\n",
            "/redirect" => b"HTTP/1.1 302 Found\r\nLocation: https://example.com\r\nContent-Length: 0\r\n\r\n",
            _ => b"HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n8\r\n12345678\r\n0\r\n\r\n",
        };
        socket.write_all(data).unwrap();
    });
    let origin = feed.api_base.trim_end_matches("/api").to_owned();
    let discovery = Discovery::qualification(&current(), feed, PUBLIC_KEY.into()).unwrap();
    let timeout = Duration::from_secs(2);
    let (_, rate) = discovery.get(&format!("{origin}/limited"), 4, timeout).await.unwrap_err().into_view(0, 1);
    assert_eq!(rate.retry_at_ms, Some(3_600_000));
    let redirect = discovery.get(&format!("{origin}/redirect"), 4, timeout).await.unwrap_err();
    assert!(redirect.message.contains("disallowed redirect"));
    let stage_temp = tempfile::tempdir().unwrap();
    let stage = journal(&stage_temp.path().join("app")).lock().unwrap().stage().unwrap();
    let limit = install::download(&discovery, &format!("{origin}/chunked"), 4, &stage, |_| {}).await.err().unwrap();
    assert!(matches!(limit.stage, Stage::Verify));
    assert!(limit.message.contains("allowed download size"));
    let offline = discovery.get(&format!("{origin}/offline"), 4, timeout).await.unwrap_err();
    assert!(offline.message.contains("internet connection"));
    assert_eq!(offline.into_view(10, 1).1.retry_at_ms, Some(900_010));
}

#[test]
fn incorrect_architecture_signature_and_old_signed_payload_never_verify() {
    let version = latest();
    let key = KeyPair::generate_unencrypted_keypair().unwrap();
    let public_key = STANDARD.encode(key.pk.to_box().unwrap().to_string());
    let name = TARGET.asset_name(&version);
    let build_offer = |bytes: &[u8], version: &Version| {
        let comment = format!("timestamp:1\tfile:{name}\tversion:{version}");
        let signature = STANDARD.encode(sign(None, &key.sk, bytes, Some(&comment), None).unwrap().to_string());
        VerifiedOffer { target: TARGET, platform: Platform { url: "https://github.com".into(), signature, name: name.clone(), size: bytes.len() as u64,
            sha256: format!("{:x}", Sha256::digest(bytes)) }, raw_manifest: serde_json::Value::Null, offer_id: "offer".into() }
    };
    let mut payload = [0; 64];
    payload[..6].copy_from_slice(b"\x7fELF\x02\x01");
    payload[8..11].copy_from_slice(b"AI\x02");
    payload[18..20].copy_from_slice(&183u16.to_le_bytes());
    let wrong = build_offer(&payload, &version);
    let error = install::verify_download(&payload, &wrong, &version, &public_key).err().unwrap();
    assert!(matches!(error.stage, Stage::Verify));
    payload[18..20].copy_from_slice(&62u16.to_le_bytes());
    let good = build_offer(&payload, &version);
    assert!(install::verify_download(&payload, &good, &version, &public_key).is_ok());
    assert!(matches!(install::verify_download(&payload, &good, &version, PUBLIC_KEY).err().unwrap().stage, Stage::Verify));
    let old = build_offer(&payload, &current());
    let error = install::verify_download(&payload, &old, &version, &public_key).err().unwrap();
    assert!(matches!(error.stage, Stage::Verify));
    assert!(error.message.contains("signed payload"));
}

#[tokio::test]
async fn startup_reconciliation_does_not_replay_or_rollback_after_migration() {
    let temp = tempfile::tempdir().unwrap();
    let path = temp.path().join("Noli.AppImage");
    std::fs::write(&path, b"old executable").unwrap();
    let journal = journal(&path);
    let lock = journal.lock().unwrap();
    let attempt = lock.start(uuid::Uuid::now_v7(), "offer".into(), current().to_string(), latest().to_string()).unwrap();
    drop(lock);
    std::fs::remove_file(&path).unwrap();
    let new_image = b"#!/bin/sh\ntouch \"$0.relaunched\"\n";
    std::fs::write(&path, new_image).unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o700)).unwrap();
    }
    let store = temp.path().join("noli.db");
    let migration_backup = temp.path().join("noli.db.pre-migration-v10");
    std::fs::write(&store, b"new schema committed").unwrap();
    std::fs::write(&migration_backup, b"old schema").unwrap();
    let updater = Updater::new(latest());
    let shutdown = Shutdown::default();
    shutdown.drafts_ready();
    updater.health.send_replace(Health::Connected(current().to_string()));
    let saw_confirming = std::sync::atomic::AtomicBool::new(false);
    reconcile(&updater, Some(journal.clone()), shutdown.ready.subscribe(), Duration::from_secs(1), &|state| {
        if state.view.operation.as_ref().is_some_and(|op| op.phase == OperationPhase::Confirming) {
            saw_confirming.store(true, Ordering::Relaxed);
        }
    }).await;
    assert!(saw_confirming.load(Ordering::Relaxed));
    let persisted = journal.read().unwrap().unwrap();
    assert_eq!(persisted.id, attempt.id);
    assert_eq!(persisted.phase, Phase::HealthFailed);
    assert!(persisted.message.unwrap().contains("reported 1.0.0, not Noli 2.0.0"));
    let state = updater.state.lock();
    assert!(state.view.operation.is_none() && state.view.completed.is_none());
    assert_eq!(state.view.recovery.as_ref().unwrap().state, Phase::HealthFailed);
    assert_eq!(std::fs::read(&attempt.backup_path).unwrap(), b"old executable");
    assert_eq!(std::fs::read(path).unwrap(), new_image);
    assert_eq!(std::fs::read(store).unwrap(), b"new schema committed");
    assert_eq!(std::fs::read(migration_backup).unwrap(), b"old schema");
    assert!(!temp.path().join("Noli.AppImage.relaunched").exists());
}

#[tokio::test]
async fn healthy_server_without_ready_renderer_does_not_confirm() {
    let temp = tempfile::tempdir().unwrap();
    let path = temp.path().join("Noli.AppImage");
    std::fs::write(&path, b"executable").unwrap();
    let journal = journal(&path);
    let attempt = journal.lock().unwrap().start(uuid::Uuid::now_v7(), "offer".into(), current().to_string(), latest().to_string()).unwrap();
    let updater = Updater::new(latest());
    updater.health.send_replace(Health::Connected(latest().to_string()));
    let shutdown = Shutdown::default();
    reconcile(&updater, Some(journal.clone()), shutdown.ready.subscribe(), Duration::from_millis(10), &|_| {}).await;
    let persisted = journal.read().unwrap().unwrap();
    assert_eq!(persisted.phase, Phase::HealthFailed);
    assert!(persisted.message.unwrap().contains("window did not become ready"));
    assert!(attempt.backup_path.exists());
}

#[tokio::test]
async fn renderer_readiness_wakes_confirmation_and_cleans_up() {
    let temp = tempfile::tempdir().unwrap();
    let path = temp.path().join("Noli.AppImage");
    std::fs::write(&path, b"executable").unwrap();
    let journal = journal(&path);
    let attempt = journal.lock().unwrap().start(uuid::Uuid::now_v7(), "offer".into(), current().to_string(), latest().to_string()).unwrap();
    let updater = Updater::new(latest());
    updater.health.send_replace(Health::Connected(latest().to_string()));
    let shutdown = Shutdown::default();
    let confirming = Notify::new();
    let publish = |state: &State| {
        if state.view.operation.as_ref().is_some_and(|op| op.phase == OperationPhase::Confirming) { confirming.notify_one(); }
    };
    tokio::join!(
        reconcile(&updater, Some(journal.clone()), shutdown.ready.subscribe(), Duration::from_secs(2), &publish),
        async {
            tokio::time::timeout(Duration::from_secs(2), confirming.notified()).await.unwrap();
            assert!(updater.state.lock().view.completed.is_none());
            shutdown.drafts_ready();
        },
    );
    assert!(updater.state.lock().view.completed.is_some());
    assert!(!attempt.backup_path.exists());
    assert!(journal.read().unwrap().is_none());
    #[cfg(unix)]
    assert_eq!(temp.path().read_dir().unwrap().count(), 1);
}

#[tokio::test]
async fn confirmation_cleanup_failure_persists_a_dismissible_attempt() {
    let temp = tempfile::tempdir().unwrap();
    let path = temp.path().join("Noli.AppImage");
    std::fs::write(&path, b"executable").unwrap();
    let journal = journal(&path);
    let attempt = journal.lock().unwrap().start(uuid::Uuid::now_v7(), "offer".into(), current().to_string(), latest().to_string()).unwrap();
    // A non-directory at the backup directory path makes complete(true)
    // fail without preventing the journal from recording recovery.
    let backup_dir = attempt.backup_path.parent().unwrap();
    std::fs::remove_dir_all(backup_dir).unwrap();
    std::fs::write(backup_dir, b"unexpected entry").unwrap();
    let updater = Updater::new(latest());
    updater.health.send_replace(Health::Connected(latest().to_string()));
    let shutdown = Shutdown::default();
    shutdown.drafts_ready();
    reconcile(&updater, Some(journal.clone()), shutdown.ready.subscribe(), Duration::from_secs(1), &|_| {}).await;
    let persisted = journal.read().unwrap().unwrap();
    assert_eq!(persisted.phase, Phase::HealthFailed);
    assert_eq!(updater.state.lock().view.recovery.as_ref().unwrap().state, Phase::HealthFailed);
    journal.lock_existing().unwrap().complete(&persisted, false).unwrap();
    assert!(journal.read().unwrap().is_none());
}
