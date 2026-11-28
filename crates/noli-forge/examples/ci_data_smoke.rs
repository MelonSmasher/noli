//! Disposable loopback qualification of the actual native byte transport.
//! No provider credential, user database, archive execution or forge CLI is used.
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
use std::{io::{Read, Seek, SeekFrom, Write}, sync::{Arc, atomic::{AtomicBool, AtomicUsize, Ordering}}, time::Duration};
use noli_forge::{artifact_cache::{self, CiDataCache}, ci_data, transport::{ActorContext, BearerCredential, NativeTransport, TransportConfig, download::{self, ByteSelection, LOG_WINDOW}}};
use noli_ui_api::*;
use parking_lot::Mutex;
use tokio::{io::{AsyncReadExt, AsyncWriteExt}, net::TcpListener};
use tokio_util::sync::CancellationToken;
pub type Result<T = ()> = std::result::Result<T, Box<dyn std::error::Error + Send + Sync>>;
const CANARY: &str = "ci-183-disposable-credential-canary";
pub const LOG_BYTES: usize = 50 * 1024 * 1024;
#[derive(Clone)]
struct Seen { path: String, authorization: bool, cookie: bool }
struct Fixture { base: String, seen: Arc<Mutex<Vec<Seen>>>, expired: Arc<AtomicBool>, calls: Arc<AtomicUsize>, stop: CancellationToken }
impl Drop for Fixture { fn drop(&mut self) { self.stop.cancel(); } }
impl Fixture {
    async fn start(storage: Option<String>) -> Result<Self> {
        let listener = TcpListener::bind("127.0.0.1:0").await?;
        let base = format!("http://{}", listener.local_addr()?);
        let seen = Arc::new(Mutex::new(Vec::new())); let expired = Arc::new(AtomicBool::new(false)); let calls = Arc::new(AtomicUsize::new(0)); let stop = CancellationToken::new();
        let state = (base.clone(), seen.clone(), expired.clone(), calls.clone(), stop.clone());
        tokio::spawn(async move {
            loop {
                let connection = tokio::select! { _ = state.4.cancelled() => return, result = listener.accept() => result };
                let Ok((mut socket, _)) = connection else { return; };
                let (base, seen, expired, calls, stop) = state.clone(); let storage = storage.clone();
                tokio::spawn(async move {
                    let mut input = Vec::new(); let mut buffer = [0; 2048];
                    loop {
                        let n = tokio::select! { _ = stop.cancelled() => return, result = socket.read(&mut buffer) => result.unwrap_or(0) };
                        if n == 0 || input.len() > 16 * 1024 { return; } input.extend_from_slice(&buffer[..n]);
                        if input.windows(4).any(|s| s == b"\r\n\r\n") { break; }
                    }
                    let input = String::from_utf8_lossy(&input);
                    let path = input.lines().next().and_then(|s| s.split_whitespace().nth(1)).unwrap_or("").to_owned();
                    let header = |name: &str| input.lines().filter_map(|line| line.split_once(':')).find(|(key, _)| key.eq_ignore_ascii_case(name)).map(|(_, value)| value.trim());
                    seen.lock().push(Seen { path: path.clone(), authorization: header("authorization").is_some(), cookie: header("cookie").is_some() });
                    calls.fetch_add(1, Ordering::SeqCst);
                    let redirect = if path == "/api/v4/logs" { Some(format!("{}/signed", storage.as_deref().unwrap_or(&base))) }
                        else if path == "/api/v4/same" { Some(format!("{base}/signed")) }
                        else if path == "/api/v4/unsafe" { Some("file:///etc/passwd".into()) }
                        else if path == "/api/v4/userinfo" { Some("https://user:secret@example.com/private".into()) }
                        else { None };
                    if let Some(location) = redirect {
                        let response = format!("HTTP/1.1 302 Found\r\nLocation: {location}\r\nSet-Cookie: forge_secret={CANARY}\r\nContent-Length: 0\r\nConnection: close\r\n\r\n");
                        let _ = socket.write_all(response.as_bytes()).await; return;
                    }
                    if expired.load(Ordering::SeqCst) { let _ = socket.write_all(b"HTTP/1.1 410 Gone\r\nContent-Length: 0\r\nConnection: close\r\n\r\n").await; return; }
                    let range = if path == "/api/v4/ignore" { None } else { header("range").and_then(|s| s.strip_prefix("bytes=")) };
                    let (start, end, status) = match range {
                        Some(range) if range.starts_with('-') => (LOG_BYTES.saturating_sub(range[1..].parse().unwrap()), LOG_BYTES - 1, 206),
                        Some(range) => { let (start, end) = range.split_once('-').unwrap(); let start = start.parse::<usize>().unwrap(); let end = end.parse::<usize>().unwrap();
                            if start >= LOG_BYTES { let _ = socket.write_all(b"HTTP/1.1 416 Range Not Satisfiable\r\nContent-Length: 0\r\nConnection: close\r\n\r\n").await; return; }
                            (start, end.min(LOG_BYTES - 1), 206) },
                        None => (0, LOG_BYTES - 1, 200),
                    };
                    let content_range = if status == 206 { format!("Content-Range: bytes {start}-{end}/{LOG_BYTES}\r\n") } else { String::new() };
                    let head = format!("HTTP/1.1 {status} Fixture\r\nContent-Type: text/plain\r\n{content_range}Content-Length: {}\r\nConnection: close\r\n\r\n", end - start + 1);
                    if socket.write_all(head.as_bytes()).await.is_err() { return; }
                    let mut position = start;
                    while position <= end {
                        let length = (end + 1 - position).min(buffer.len());
                        for (index, byte) in buffer[..length].iter_mut().enumerate() { *byte = b'a' + ((position + index) % 26) as u8; }
                        if socket.write_all(&buffer[..length]).await.is_err() { return; } position += length;
                    }
                    let _ = socket.shutdown().await;
                });
            }
        });
        Ok(Self { base, seen, expired, calls, stop })
    }
    fn client(&self) -> Result<noli_forge::transport::ForgeClient> {
        let transport = NativeTransport::new(TransportConfig { allow_loopback_http: true, request_timeout: Duration::from_secs(30), requests_per_window: 1000, ..Default::default() })?;
        let origin = ForgeOrigin { artifact_registry_base: None, id: ForgeOriginId(self.base.clone()), provider: ForgeKind::Gitlab, web_base: self.base.clone(), rest_base: format!("{}/api/v4", self.base), graphql_base: None, ca_policy: None, revision: 1 };
        Ok(transport.client(origin, None, ActorContext::Account { id: ForgeAccountId("0199d3a0-0000-7000-8000-000000000183".into()), credential: BearerCredential::new(CANARY)? })?)
    }
}
pub async fn credential_canary() -> Result {
    let storage = Fixture::start(None).await?; let forge = Fixture::start(Some(storage.base.clone())).await?;
    let client = forge.client()?; let directory = tempfile::tempdir()?; let cache = CiDataCache::new(directory.path())?; let cancel = CancellationToken::new();
    for path in ["logs", "same"] {
        let downloaded = download::fetch(&client, path.into(), ByteSelection::Range { offset: 0, length: 64 }, cache.stage()?, &cancel).await?;
        assert_eq!(downloaded.receipt.bytes, 64);
    }
    let signed = storage.seen.lock(); assert_eq!(signed.len(), 1); assert!(!signed[0].authorization && !signed[0].cookie);
    let provider = forge.seen.lock(); assert_eq!(provider.len(), 3);
    assert!(provider.iter().filter(|s| s.path.starts_with("/api/")).all(|s| s.authorization && !s.cookie));
    assert!(provider.iter().filter(|s| s.path == "/signed").all(|s| !s.authorization && !s.cookie));
    drop(provider); drop(signed);
    // A provider-observed arbitrary release link is anonymous on its first hop too.
    for destination in [format!("{}/api/v4/same",forge.base),format!("{}/signed",storage.base)] {
        let before=forge.seen.lock().len();
        let downloaded=download::fetch_public(&client,destination,ByteSelection::Range {offset:0,length:64},cache.stage()?,&cancel).await?;
        assert_eq!(downloaded.receipt.bytes,64);
        assert!(forge.seen.lock()[before..].iter().all(|seen|!seen.authorization && !seen.cookie));
        assert!(storage.seen.lock().iter().all(|seen|!seen.authorization && !seen.cookie));
    }
    for path in ["unsafe", "userinfo"] { assert!(download::fetch(&client, path.into(), ByteSelection::Tail { length: 64 }, cache.stage()?, &cancel).await.is_err()); }
    let debug = format!("{client:?}"); assert!(!debug.contains(CANARY));
    println!("CI_DATA_CANARY_OK actual provider credentials present; signed cross-origin and same-origin receive neither authorization nor cookies"); Ok(())
}
pub async fn large_log() -> Result {
    let storage = Fixture::start(None).await?; let forge = Fixture::start(Some(storage.base.clone())).await?; let client = forge.client()?;
    let directory = tempfile::tempdir()?; let cache = CiDataCache::new(directory.path())?; let cancel = CancellationToken::new();
    for selection in [ByteSelection::Range { offset: 24 * 1024 * 1024, length: LOG_WINDOW }, ByteSelection::Tail { length: LOG_WINDOW }] {
        let mut downloaded = download::fetch(&client, "logs".into(), selection, cache.stage()?, &cancel).await?;
        let bytes = artifact_cache::read_log(downloaded.file.as_file_mut())?;
        assert_eq!(bytes.len(), LOG_WINDOW); assert_eq!(downloaded.file.as_file().metadata()?.len(), LOG_WINDOW as u64);
        assert_eq!(downloaded.receipt.total, Some(LOG_BYTES as u64)); assert!(downloaded.receipt.truncated);
        for (index, byte) in bytes.iter().enumerate() { assert_eq!(*byte, b'a' + ((downloaded.receipt.offset as usize + index) % 26) as u8); }
    }
    // Real 50MB body on the wire when a provider ignores Range: only the bounded
    // tail stays in RAM and private storage, never the complete log.
    let mut ignored = download::fetch(&client, "ignore".into(), ByteSelection::Tail { length: LOG_WINDOW }, cache.stage()?, &cancel).await?;
    assert_eq!(ignored.receipt.offset, (LOG_BYTES - LOG_WINDOW) as u64);
    assert_eq!(artifact_cache::read_log(ignored.file.as_file_mut())?.len(), LOG_WINDOW);
    storage.expired.store(true, Ordering::SeqCst);
    let before = forge.calls.load(Ordering::SeqCst);
    let unavailable = download::fetch(&client, "logs".into(), ByteSelection::Tail { length: LOG_WINDOW }, cache.stage()?, &cancel).await?;
    assert_eq!(unavailable.receipt.status, 410); assert_eq!(unavailable.receipt.bytes, 0);
    assert_eq!(forge.calls.load(Ordering::SeqCst), before + 1, "Expired descriptor must be re-fetched through the authorized provider");
    storage.expired.store(false, Ordering::SeqCst);
    let refreshed = download::fetch(&client, "logs".into(), ByteSelection::Tail { length: 64 }, cache.stage()?, &cancel).await?; assert_eq!(refreshed.receipt.bytes, 64);
    let cancelled = CancellationToken::new(); cancelled.cancel();
    assert!(download::fetch(&client, "logs".into(), ByteSelection::Tail { length: 64 }, cache.stage()?, &cancelled).await.is_err());
    println!("CI_DATA_50MB_OK ranged and range-ignored 50MB logs, bounded windows, native410, authorized descriptor refresh and cancellation"); Ok(())
}
fn archive(entries: &[(&str, &[u8])], compression: zip::CompressionMethod) -> Result<tempfile::NamedTempFile> {
    let mut file = tempfile::NamedTempFile::new()?;
    { let mut writer = zip::ZipWriter::new(file.as_file_mut());
      for (name, bytes) in entries { writer.start_file(*name, zip::write::SimpleFileOptions::default().compression_method(compression))?; writer.write_all(bytes)?; }
      writer.finish()?; }
    file.seek(SeekFrom::Start(0))?; Ok(file)
}
pub fn artifact_limits() -> Result {
    let cancel = CancellationToken::new();
    let mut valid = archive(&[("tests/report.xml", b"<testsuite><testcase name='pass'/><testcase name='bad'><failure message='failed'/></testcase></testsuite>")], zip::CompressionMethod::Stored)?;
    let inspected = artifact_cache::inspect_archive(valid.as_file_mut(), true, &cancel)?;
    assert_eq!(inspected.entries.len(), 1); assert_eq!(inspected.junit_files, 1); assert_eq!(ci_data::report_passed(&inspected.reports), Some(false));
    for name in ["../escape", "/absolute", "C:/escape", "a\\..\\escape", "a/../escape", "a//escape", "a./escape"] {
        let mut file = archive(&[(name, b"hostile")], zip::CompressionMethod::Stored)?;
        assert!(artifact_cache::inspect_archive(file.as_file_mut(), false, &cancel).is_err(), "accepted path {name}");
    }
    let bomb = vec![b'0'; 1024 * 1024]; let mut file = archive(&[("bomb.txt", &bomb)], zip::CompressionMethod::Deflated)?;
    assert!(file.as_file().metadata()?.len() < (bomb.len() / 100) as u64);
    assert!(artifact_cache::inspect_archive(file.as_file_mut(), false, &cancel).is_err());
    let names: Vec<_> = (0..=artifact_cache::MAX_ENTRIES).map(|i| format!("file-{i}")).collect();
    let entries: Vec<_> = names.iter().map(|name| (name.as_str(), b"x".as_slice())).collect();
    let mut file = archive(&entries, zip::CompressionMethod::Stored)?; assert!(artifact_cache::inspect_archive(file.as_file_mut(), false, &cancel).is_err());
    assert!(artifact_cache::parse_junit(b"<!DOCTYPE x [<!ENTITY e SYSTEM 'file:///etc/passwd'>]><testsuite>&e;</testsuite>", "report.xml").is_err());
    assert_eq!(ci_data::report_passed(&[]), None);
    let cleaned = ci_data::display_text("Authorization: Bearer credential-canary\nghp_fixture_secret\n<script>untrusted</script>\x1b[31mred", 1024);
    assert!(!cleaned.contains("credential-canary") && !cleaned.contains("ghp_fixture_secret") && !cleaned.contains('\x1b'));
    assert!(cleaned.contains("<script>untrusted</script>"), "Rendering, not redaction, escapes HTML");
    let (expanded_redaction, truncated) = ci_data::display_text_bounded(&"ghp_x ".repeat(LOG_WINDOW / 6), LOG_WINDOW);
    assert!(truncated); assert!(expanded_redaction.len() <= LOG_WINDOW); assert!(!expanded_redaction.contains("ghp_x"));
    let (unicode, truncated) = ci_data::display_text_bounded("ab\u{1f600}", 4);
    assert_eq!(unicode, "ab"); assert!(truncated);
    println!("CI_DATA_ARCHIVE_LIMITS_OK positive ZIP/JUnit control, traversal, decompression ratio, entry count, DTD and absent-report cases"); Ok(())
}
pub fn cache_restart() -> Result {
    let directory = tempfile::tempdir()?;
    let active = CiDataCache::new(directory.path())?;
    let mut retained = active.stage()?; retained.write_all(b"active-private-bytes")?;
    let abandoned = tempfile::Builder::new().prefix("ci-private-").tempdir_in(directory.path())?.keep();
    std::fs::write(abandoned.join("lease"), b"")?;
    std::fs::write(abandoned.join("pending-crashed-download"), b"abandoned-private-bytes")?;
    let unrelated = directory.path().join("ci-private-unowned"); std::fs::create_dir(&unrelated)?;
    std::fs::write(unrelated.join("keep"), b"not-a-cache")?;
    let restarted = CiDataCache::new(directory.path())?;
    assert!(!abandoned.exists(), "Restart must discard crashed private downloads");
    assert_eq!(std::fs::read(retained.path())?, b"active-private-bytes", "Another live cache must not be reclaimed");
    assert!(unrelated.join("keep").exists(), "Directories without our lease must remain untouched");
    drop(restarted); drop(retained); drop(active);
    println!("CI_DATA_CACHE_RESTART_OK abandoned bytes removed, active and unrelated storage retained"); Ok(())
}
#[tokio::main]
async fn main() -> Result {
    credential_canary().await?; large_log().await?; artifact_limits()?; cache_restart()?;
    println!("CI_DATA_NATIVE_OK"); Ok(())
}
