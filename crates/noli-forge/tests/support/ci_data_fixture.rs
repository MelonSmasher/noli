//! Native TLS byte endpoints used by the real Pool/Chromium fixture.
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
use std::{io::Write, sync::atomic::{AtomicBool, AtomicU8, Ordering}};
use noli_ui_api::ForgeKind;
use parking_lot::Mutex;
use serde_json::json;
use tokio::io::{AsyncWrite, AsyncWriteExt};
use super::{Fixture, SHA, TOKEN, TOKEN_B};
pub const LOG_BYTES: usize = 50 * 1024 * 1024;
const PREFIX: &[u8] = b"Native 50MB CI log\n<script>window.__ciInjected=true</script>\nAuthorization: Bearer ci-log-secret-canary\n";
#[derive(Default)]
pub struct DataFixture {
    pub expired: AtomicBool,
    pub archive_mode: AtomicU8,
    pub signed: Mutex<Vec<(bool, bool)>>,
    pub status: std::sync::atomic::AtomicU16,
    pub gate: Mutex<Option<std::sync::Arc<super::ReadGate>>>,
}
impl DataFixture {
    pub fn pause(&self) -> std::sync::Arc<super::ReadGate> {
        let gate = std::sync::Arc::new(super::ReadGate { suffix: String::new(), entered: Default::default(), release: Default::default() });
        assert!(self.gate.lock().replace(gate.clone()).is_none());
        gate
    }
    pub async fn serve(&self, stream: &mut (impl AsyncWrite + Unpin), target: &str, headers: &str, provider: ForgeKind, base: &str) -> bool {
        let url = url::Url::parse(&format!("https://fixture.invalid{target}")).unwrap(); let path = url.path();
        let log = path.ends_with("/logs") || path.ends_with("/trace") || path.starts_with("/ci-signed/log/");
        let archive = path.ends_with("/zip") || path.ends_with("/artifacts") && path.contains("/jobs/") || path.starts_with("/ci-signed/archive/");
        if !log && !archive { return false; }
        let header = |name: &str| headers.lines().filter_map(|line| line.split_once(':')).find(|(key,_)| key.eq_ignore_ascii_case(name)).map(|(_,value)| value.trim());
        let signed = path.starts_with("/ci-signed/");
        let auth = header("authorization");
        if signed {
            self.signed.lock().push((auth.is_some(), header("cookie").is_some()));
            if auth.is_some() || header("cookie").is_some() { status(stream, 500).await; return true; }
        } else if !matches!(auth.and_then(|v| v.strip_prefix("Bearer ")), Some(TOKEN) | Some(TOKEN_B)) { status(stream, 401).await; return true; }
        let gate = self.gate.lock().take();
        if let Some(gate) = gate { gate.entered.notify_one(); gate.release.notified().await; }
        let forced = self.status.load(Ordering::SeqCst);
        if forced != 0 { status(stream, forced).await; return true; }
        if self.expired.load(Ordering::SeqCst) { status(stream, 410).await; return true; }
        if provider == ForgeKind::Github && !signed {
            let id = if log { path.split('/').rev().nth(1).unwrap() } else { path.split('/').rev().nth(1).unwrap() };
            let destination = format!("{base}/ci-signed/{}/{id}?signed=disposable", if log { "log" } else { "archive" });
            let response = format!("HTTP/1.1 302 Found\r\nLocation: {destination}\r\nSet-Cookie: forge-secret=must-not-travel\r\nContent-Length: 0\r\nConnection: close\r\n\r\n");
            let _ = stream.write_all(response.as_bytes()).await; return true;
        }
        if archive {
            let mode = if path.ends_with("/602") { 1 } else if path.ends_with("/603") { 2 } else { self.archive_mode.load(Ordering::SeqCst) };
            let bytes = archive_bytes(mode);
            let head = format!("HTTP/1.1 200 OK\r\nContent-Type: application/zip\r\nContent-Length: {}\r\nConnection: close\r\n\r\n", bytes.len());
            let _ = stream.write_all(head.as_bytes()).await; let _ = stream.write_all(&bytes).await; return true;
        }
        let (start, end) = match header("range").and_then(|v| v.strip_prefix("bytes=")) {
            Some(value) if value.starts_with('-') => (LOG_BYTES.saturating_sub(value[1..].parse().unwrap()), LOG_BYTES - 1),
            Some(value) => { let (start,end) = value.split_once('-').unwrap(); (start.parse::<usize>().unwrap(), end.parse::<usize>().unwrap().min(LOG_BYTES-1)) },
            None => (0,LOG_BYTES-1),
        };
        if start >= LOG_BYTES || start > end { status(stream, 416).await; return true; }
        let head = format!("HTTP/1.1 206 Partial Content\r\nContent-Range: bytes {start}-{end}/{LOG_BYTES}\r\nContent-Type: text/plain\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",end-start+1);
        if stream.write_all(head.as_bytes()).await.is_err() { return true; }
        let mut position = start; let mut chunk = [0;8192];
        while position <= end {
            let length = (end+1-position).min(chunk.len());
            for (index,byte) in chunk[..length].iter_mut().enumerate() { let offset=position+index; *byte=PREFIX.get(offset).copied().unwrap_or(if offset%100 == 99 {b'\n'} else {b'a'+(offset%26) as u8}); }
            if stream.write_all(&chunk[..length]).await.is_err() { break; } position += length;
        }
        true
    }
}
async fn status(stream: &mut (impl AsyncWrite + Unpin), code: u16) { let _=stream.write_all(format!("HTTP/1.1 {code} Fixture\r\nContent-Length: 0\r\nConnection: close\r\n\r\n").as_bytes()).await; }
fn archive_bytes(mode:u8)->Vec<u8> {
    let mut writer=zip::ZipWriter::new(std::io::Cursor::new(Vec::new()));
    let name=if mode==1 {"../escape"} else {"reports/junit.xml"};
    writer.start_file(name,zip::write::SimpleFileOptions::default().compression_method(if mode==2 {zip::CompressionMethod::Deflated}else{zip::CompressionMethod::Stored})).unwrap();
    if mode==2 {writer.write_all(&vec![b'0';1024*1024]).unwrap();}
    else {writer.write_all(b"<testsuite tests='2'><testcase name='passes'/><testcase name='fails'><failure message='&lt;script&gt;untrusted&lt;/script&gt;'>failure detail</failure></testcase></testsuite>").unwrap();}
    writer.finish().unwrap().into_inner()
}
pub fn seed(fixture:&Fixture) {
    let base=&fixture.origin.web_base;let github=fixture.origin.provider==ForgeKind::Github;
    let root=if github {"/api/v3/repos/group/repo"} else {"/api/v4/projects/71"};
    if github {
        let current=fixture.replies.lock().get(&format!("{root}/actions/runs/501")).unwrap().body.clone();
        fixture.set(&format!("{root}/actions/runs/501/attempts/2"),current);
        for attempt in 1..=2 {
            let id=800+attempt;
            let mut job=fixture.replies.lock().get(&format!("{root}/actions/runs/501/attempts/{attempt}/jobs")).unwrap().body["jobs"][0].clone();
            job["check_run_url"]=json!(format!("{base}{root}/check-runs/{id}")); fixture.set(&format!("{root}/actions/jobs/{id}"),job);
            fixture.set(&format!("{root}/check-runs/{id}"),json!({"id":id,"head_sha":SHA,"name":"Unit tests","check_suite":{"id":701}}));
            fixture.set(&format!("{root}/check-runs/{id}/annotations"),json!([{"title":"Failed assertion","annotation_level":"failure","message":"<script>window.__ciInjected=true</script>","path":"tests/spec.rs","start_line":12}]));
        }
        fixture.set(&format!("{root}/actions/runs/501/artifacts"),json!({"artifacts":[
            {"id":601,"name":"test-reports","size_in_bytes":512,"expired":false,"expires_at":null,"workflow_run":{"id":501,"head_sha":SHA}},
            {"id":602,"name":"zip-slip","size_in_bytes":512,"expired":false,"expires_at":null,"workflow_run":{"id":501,"head_sha":SHA}},
            {"id":603,"name":"decompression-bomb","size_in_bytes":2048,"expired":false,"expires_at":null,"workflow_run":{"id":501,"head_sha":SHA}}
        ]}));
    } else {
        for (id,status) in [(801,"success"),(802,"manual"),(803,"failed"),(804,"canceled")] {
            fixture.set(&format!("{root}/jobs/{id}"),json!({"id":id,"name":"Fixture job","status":status,"pipeline":{"id":501,"sha":SHA},"commit":{"id":SHA},"erased_at":null,"artifacts_file":{"filename":"reports.zip","size":512},"artifacts_expire_at":null}));
        }
        fixture.set(&format!("{root}/pipelines/501/test_report"),json!({"total_count":2,"success_count":1,"failed_count":1,"error_count":0,"skipped_count":0,"test_suites":[{"name":"Unit tests","test_cases":[{"name":"passes","status":"success"},{"name":"fails","status":"failed","system_output":"<script>window.__ciInjected=true</script>"}]}]}));
    }
}
