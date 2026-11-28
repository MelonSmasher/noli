//! Native byte reads share the selected actor's transport and budget. Signed URLs
//! live only for one request. Every redirect, including same-origin hops, is anonymous.
use std::{collections::VecDeque, fs::File, net::{IpAddr, SocketAddr}, sync::Arc};
use reqwest::header;
use tempfile::NamedTempFile;
use tokio::io::AsyncWriteExt;
use tokio_util::sync::CancellationToken;
use url::Url;
use super::{ActorContext, ApiBody, ApiRequest, ApiResponse, ForgeClient, ForgeRequester, Priority, Validators, cancelled, http, same_origin, scheduler::BudgetKind, trust::parse_url};
use crate::ForgeError;

pub const LOG_WINDOW: usize = 256 * 1024;
pub const ARCHIVE_BYTES: usize = 32 * 1024 * 1024;
const LOG_SCAN_BYTES: u64 = 64 * 1024 * 1024;

#[derive(Clone, Copy, Debug)]
pub enum ByteSelection { Range { offset: u64, length: usize }, Tail { length: usize }, Archive }
impl ByteSelection {
    fn validate(self) -> Result<(), ForgeError> {
        match self {
            Self::Range { offset, length } if length > 0 && length <= LOG_WINDOW && offset.checked_add(length as u64).is_some() => Ok(()),
            Self::Tail { length } if length > 0 && length <= LOG_WINDOW => Ok(()),
            Self::Archive => Ok(()),
            _ => Err(ForgeError::Input("Invalid bounded byte selection.".into())),
        }
    }
    fn range(self) -> Option<String> {
        match self {
            Self::Range { offset, length } => Some(format!("bytes={offset}-{}", offset + length as u64 - 1)),
            Self::Tail { length } => Some(format!("bytes=-{length}")),
            Self::Archive => None,
        }
    }
}
#[derive(Debug, Clone)]
pub struct DownloadReceipt {
    pub status: u16,
    pub offset: u64,
    pub bytes: u64,
    pub total: Option<u64>,
    pub truncated: bool,
    pub signed: bool,
}
/// Staging ownership survives dropped futures and abandoned blocking-task results.
/// Only blocking storage jobs may take the underlying tempfile for installation.
pub struct PrivateTempFile {
    file: Option<NamedTempFile>,
    cleanup: tokio::runtime::Handle,
    admission: Option<Arc<tokio::sync::OwnedSemaphorePermit>>,
}
impl std::fmt::Debug for PrivateTempFile {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result { f.write_str("PrivateTempFile") }
}
// The option is empty only while consuming or dropping this owner.
#[allow(clippy::expect_used)]
impl PrivateTempFile {
    pub fn as_file(&self) -> &File { self.file.as_ref().expect("private staging file").as_file() }
    pub fn as_file_mut(&mut self) -> &mut File { self.file.as_mut().expect("private staging file").as_file_mut() }
    pub fn path(&self) -> &std::path::Path { self.file.as_ref().expect("private staging file").path() }
    pub fn with_admission(mut self, admission: Arc<tokio::sync::OwnedSemaphorePermit>) -> Self { self.admission = Some(admission); self }
    /// Call inside the blocking storage job that consumes the file.
    pub fn into_inner(mut self) -> NamedTempFile { self.file.take().expect("private staging file") }
}
impl From<NamedTempFile> for PrivateTempFile {
    fn from(file: NamedTempFile) -> Self { Self { file: Some(file), cleanup: tokio::runtime::Handle::current(), admission: None } }
}
impl Drop for PrivateTempFile {
    fn drop(&mut self) {
        if let Some(file) = self.file.take() {
            let admission = self.admission.take();
            self.cleanup.spawn_blocking(move || { drop(file); drop(admission); });
        }
    }
}
pub struct DownloadedFile { pub file: PrivateTempFile, pub receipt: DownloadReceipt }
#[derive(Clone)]
pub(super) struct DownloadIntent {
    selection: ByteSelection,
    file: Arc<File>,
    public_url: Option<String>,
    max_bytes: usize,
    same_origin_only: bool,
}

/// `file` must be a new private staging file. Cleanup stays off the async worker,
/// including when this future is never polled or its caller stops waiting.
/// The caller rechecks its repository/job/attempt authority before publishing it.
pub fn fetch<'a>(
    client: &'a (impl ForgeRequester + ?Sized), path: String, selection: ByteSelection,
    file: impl Into<PrivateTempFile>, cancel: &'a CancellationToken,
) -> impl Future<Output = Result<DownloadedFile, ForgeError>> + 'a {
    let mut request = ApiRequest::get(path);
    request.max_bytes = ARCHIVE_BYTES;
    fetch_to_file(client, request, selection, file.into(), None, cancel)
}

/// Private provider files retain their 16 MiB cap and same-origin redirect policy.
pub(crate) fn fetch_selected_file<'a>(client: &'a (impl ForgeRequester + ?Sized), path: String, file: NamedTempFile, cancel: &'a CancellationToken) -> impl Future<Output = Result<DownloadedFile, ForgeError>> + 'a {
    fetch_to_file(client, ApiRequest::selected_file_download(path), ByteSelection::Archive, file.into(), None, cancel)
}

async fn fetch_to_file(client: &(impl ForgeRequester + ?Sized), mut request: ApiRequest, selection: ByteSelection, file: PrivateTempFile, public_url: Option<String>, cancel: &CancellationToken) -> Result<DownloadedFile, ForgeError> {
    selection.validate()?;
    if cancel.is_cancelled() { return Err(cancelled()); }
    let (file, writable) = tokio::task::spawn_blocking(move || {
        let metadata = file.as_file().metadata().map_err(storage)?;
        if !metadata.is_file() || metadata.len() != 0 { return Err(ForgeError::Input("Downloads require an empty private staging file.".into())); }
        let writable = file.as_file().try_clone().map_err(storage)?;
        Ok((file, writable))
    }).await.map_err(|_| protocol("Private CI byte preparation stopped."))??;
    request.download = Some(DownloadIntent { selection, file: Arc::new(writable), public_url, max_bytes: request.max_bytes, same_origin_only: matches!(request.private_response, Some(super::PrivateResponse::SelectedFile)) });
    let response = client.request(request, cancel).await?;
    if cancel.is_cancelled() { return Err(cancelled()); }
    let ApiBody::Download(receipt) = response.body else { return Err(protocol("Native download returned a non-download response.")); };
    Ok(DownloadedFile { file, receipt })
}

/// Fetch an exact provider-observed link anonymously. Callers must resolve and
/// revalidate its containing resource; this is not a model-facing URL proxy.
pub fn fetch_public<'a>(client: &'a (impl ForgeRequester + ?Sized), url: String, selection: ByteSelection, file: NamedTempFile, cancel: &'a CancellationToken) -> impl Future<Output = Result<DownloadedFile, ForgeError>> + 'a {
    let file = PrivateTempFile::from(file);
    async move {
        if url.len() > 16 * 1024 { return Err(protocol("Public downloads require a bounded URL.")); }
        let mut request = ApiRequest::get("");
        request.max_bytes = ARCHIVE_BYTES;
        fetch_to_file(client, request, selection, file, Some(url), cancel).await
    }
}
fn storage(_: std::io::Error) -> ForgeError { ForgeError::Failed("Private CI byte storage failed.".into()) }
fn protocol(message: &str) -> ForgeError { ForgeError::Failed(message.into()) }

impl ForgeClient {
    pub(super) async fn execute_download(&self, request: ApiRequest, cancel: &CancellationToken) -> Result<ApiResponse, ForgeError> {
        if self.oauth_only || !matches!(self.actor, ActorContext::Account { .. }) || request.is_mutation() || !request.query.is_empty() {
            return Err(ForgeError::Input("Byte downloads require an authorized provider read.".into()));
        }
        let intent = request.download.as_ref().ok_or_else(|| protocol("Missing byte intent."))?;
        intent.selection.validate()?;
        let super::Intent::Rest { path, method: None, body: None } = &request.intent else { return Err(ForgeError::Input("Byte downloads require a native REST path.".into())); };
        let url=match &intent.public_url {
            Some(url)=>parse_url(url,self.config.allow_loopback_http)?,
            None=>self.origin.rest_url(path)?,
        };
        tokio::select! {
            biased;
            _ = cancel.cancelled() => Err(cancelled()),
            result = tokio::time::timeout(self.config.request_timeout, self.download_once(url, intent, cancel)) =>
                result.unwrap_or_else(|_| Err(protocol("CI download deadline expired."))),
        }
    }
    async fn download_once(&self, mut url: Url, intent: &DownloadIntent, cancel: &CancellationToken) -> Result<ApiResponse, ForgeError> {
        let _permit = self.scheduler.acquire(Priority::Interactive, false, BudgetKind::Rest, 1, cancel).await?;
        let mut signed = intent.public_url.is_some();
        for hop in 0..=self.config.max_redirects {
            if cancel.is_cancelled() { return Err(cancelled()); }
            // The origin's explicit CA policy never travels to another host. New
            // external pools pin checked public DNS answers for this one hop.
            let external;
            let client = if same_origin(&self.origin.rest, &url) { &self.http } else {
                external = public_download_client(&url, &self.config).await?;
                &external
            };
            let mut builder = client.get(url.clone()).header(header::ACCEPT_ENCODING, "identity").header(header::ACCEPT, "application/octet-stream");
            if let Some(range) = intent.selection.range() { builder = builder.header(header::RANGE, range); }
            if !signed {
                let ActorContext::Account { credential, .. } = &self.actor else { return Err(ForgeError::Auth("Select a forge account.".into())); };
                builder = builder.header(header::AUTHORIZATION, credential.0.clone());
                if self.origin.origin.provider == noli_ui_api::ForgeKind::Github { builder = builder.header("X-GitHub-Api-Version", "2022-11-28"); }
            }
            let response = builder.send().await.map_err(|_| protocol("Native CI download connection or TLS verification failed."))?;
            if !signed { self.scheduler.observe_headers(BudgetKind::Rest, response.headers()); }
            let status = response.status().as_u16();
            if matches!(status, 301 | 302 | 303 | 307 | 308) {
                if hop == self.config.max_redirects { return Err(protocol("CI download redirect limit exceeded.")); }
                let locations = response.headers().get_all(header::LOCATION);
                let mut locations = locations.iter();
                let location = locations.next().and_then(|v| v.to_str().ok()).filter(|v| v.len() <= 16 * 1024).ok_or_else(|| protocol("CI redirect has no bounded location."))?;
                if locations.next().is_some() { return Err(protocol("CI redirect has ambiguous locations.")); }
                let next = url.join(location).map_err(|_| protocol("Invalid CI redirect."))?;
                let next = parse_url(next.as_str(), self.config.allow_loopback_http)?;
                if url.scheme() == "https" && next.scheme() != "https" { return Err(protocol("CI redirect cannot downgrade TLS.")); }
                if intent.same_origin_only && !same_origin(&self.origin.rest,&next) {return Err(ForgeError::PermissionDenied("Private file redirects must remain on the selected provider origin.".into()));}
                // A trusted provider response delegates only anonymous retrieval.
                // Never retain bearer headers, cookies, referrers, or a signed URL.
                signed = true;
                url = next;
                continue;
            }
            if !signed && status == 401 { return Err(ForgeError::Auth("The forge rejected CI download authorization.".into())); }
            if !signed && status == 403 { return Err(ForgeError::PermissionDenied("The selected account cannot download this CI data.".into())); }
            if status == 429 {
                let delay = self.scheduler.backoff(response.headers(), 0, true);
                return Err(ForgeError::RateLimited {
                    message: format!("CI download rate limit reached; shared backoff remaining {} ms.", super::scheduler::retry_after_ms(delay)),
                    retry_after_ms: Some(super::scheduler::retry_after_ms(self.scheduler.retry_delay(Priority::Interactive, false, BudgetKind::Rest, 1))),
                });
            }
            // The typed receipt retains no response headers, signed URLs or cookies.
            let receipt = if matches!(status, 200 | 206) {
                consume(response, intent, signed, cancel).await?
            } else if matches!(status, 202 | 204 | 404 | 410 | 416) || signed && matches!(status, 401 | 403) {
                DownloadReceipt { status, offset: 0, bytes: 0, total: None, truncated: false, signed }
            } else { return Err(protocol("The provider could not supply CI bytes.")); };
            return Ok(ApiResponse { status, headers: header::HeaderMap::new(), body: ApiBody::Download(receipt), validators: Validators::default(), truncation: None });
        }
        Err(protocol("CI download redirect limit exceeded."))
    }
}

/// Public-address pinning prevents a provider-supplied storage hostname from
/// rebinding to a local service. The explicitly trusted provider itself may be private.
pub(super) async fn public_download_client(url: &Url, config: &super::TransportConfig) -> Result<reqwest::Client, ForgeError> {
    let host = url.host_str().ok_or_else(|| protocol("Missing storage host."))?;
    let port = url.port_or_known_default().ok_or_else(|| protocol("Missing storage port."))?;
    let addresses: Vec<SocketAddr> = tokio::net::lookup_host((host.trim_matches(['[', ']']), port)).await
        .map_err(|_| protocol("Storage hostname resolution failed."))?.take(33).collect();
    if addresses.is_empty() || addresses.len() > 32 || addresses.iter().any(|address| !public_ip(address.ip()) && !(config.allow_loopback_http && url.scheme() == "http" && address.ip().is_loopback())) {
        return Err(ForgeError::PermissionDenied("CI storage redirects must resolve to public addresses outside the trusted provider origin.".into()));
    }
    http::client_builder(config, None).resolve_to_addrs(host, &addresses).build().map_err(|_| protocol("Cannot create anonymous CI storage client."))
}
fn public_ip(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(ip) => {
            let o = ip.octets();
            !ip.is_private() && !ip.is_loopback() && !ip.is_link_local() && !ip.is_broadcast() && !ip.is_documentation()
                && !ip.is_unspecified() && !ip.is_multicast() && o[0] != 0 && o[0] < 240
                && !(o[0] == 100 && (64..=127).contains(&o[1])) && !(o[0] == 198 && (18..=19).contains(&o[1]))
                && !(o[0] == 192 && o[1] == 0 && o[2] == 0)
        },
        IpAddr::V6(ip) => {
            let s = ip.segments();
            !ip.is_loopback() && !ip.is_unspecified() && !ip.is_multicast() && (s[0] & 0xe000) == 0x2000
                && !(s[0] == 0x2001 && (s[1] <= 0x01ff || s[1] == 0x0db8)) && s[0] != 0x2002
        },
    }
}
fn unique_header<'a>(headers: &'a header::HeaderMap, name: header::HeaderName) -> Result<Option<&'a str>, ForgeError> {
    let values = headers.get_all(name); let mut iter = values.iter();
    let first = iter.next().map(|value| value.to_str().map_err(|_| protocol("Invalid byte response header."))).transpose()?;
    if iter.next().is_some() { return Err(protocol("Ambiguous byte response header.")); }
    Ok(first)
}
fn content_range(value: &str) -> Result<(u64, u64, u64), ForgeError> {
    let (range, total) = value.strip_prefix("bytes ").and_then(|v| v.split_once('/')).ok_or_else(|| protocol("Invalid CI byte range."))?;
    let (start, end) = range.split_once('-').ok_or_else(|| protocol("Invalid CI byte range."))?;
    let start: u64 = start.parse().map_err(|_| protocol("Invalid CI byte range."))?;
    let end: u64 = end.parse().map_err(|_| protocol("Invalid CI byte range."))?;
    let total: u64 = total.parse().map_err(|_| protocol("Invalid CI byte total."))?;
    if start > end || end >= total { return Err(protocol("Inconsistent CI byte range.")); }
    Ok((start, end, total))
}
async fn consume(mut response: reqwest::Response, intent: &DownloadIntent, signed: bool, cancel: &CancellationToken) -> Result<DownloadReceipt, ForgeError> {
    let status = response.status().as_u16();
    if unique_header(response.headers(), header::CONTENT_ENCODING)?.is_some_and(|v| v != "identity") { return Err(protocol("CI byte responses must not use HTTP compression.")); }
    let declared = unique_header(response.headers(), header::CONTENT_LENGTH)?.map(|v| v.parse::<u64>().map_err(|_| protocol("Invalid CI byte length."))).transpose()?;
    let range = unique_header(response.headers(), header::CONTENT_RANGE)?.map(content_range).transpose()?;
    if (status == 206) != range.is_some() { return Err(protocol("CI partial response is missing a precise range.")); }
    let (base, total) = range.map(|(start, _, total)| (start, Some(total))).unwrap_or((0, declared));
    let (offset, limit, tail) = match intent.selection {
        ByteSelection::Archive => {
            if range.is_some() || declared.is_some_and(|n|n>intent.max_bytes as u64) {return Err(protocol("Artifact exceeds the compressed byte limit or is incomplete."));}
            (0,intent.max_bytes,false)
        },
        ByteSelection::Range { offset, length } => {
            if range.is_some_and(|(start, end, _)| start != offset || end - start + 1 > length as u64) { return Err(protocol("Provider returned a different log range.")); }
            if range.is_none() && offset > LOG_SCAN_BYTES { return Err(protocol("Provider ignores ranges beyond the bounded scan limit.")); }
            (offset, length, false)
        },
        ByteSelection::Tail { length } => {
            if range.is_some_and(|(start, end, total)| end + 1 != total || start != total.saturating_sub(length as u64)) { return Err(protocol("Provider returned a different log tail.")); }
            (base, length, range.is_none())
        },
    };
    let archive = matches!(intent.selection, ByteSelection::Archive);
    let source = intent.file.clone();
    let writable = tokio::task::spawn_blocking(move || source.try_clone().map_err(storage))
        .await.map_err(|_| protocol("Private CI byte preparation stopped."))??;
    let mut file = tokio::fs::File::from_std(writable);
    let mut window = VecDeque::with_capacity(if archive { 0 } else { limit });
    let mut seen = 0u64;
    let mut stored = 0u64;
    let mut stopped = false;
    while let Some(chunk) = tokio::select! { biased; _ = cancel.cancelled() => return Err(cancelled()), result = response.chunk() => result.map_err(|_| protocol("CI byte stream was interrupted."))? } {
        let next = seen.checked_add(chunk.len() as u64).ok_or_else(|| protocol("CI byte count overflow."))?;
        if next>if archive {limit as u64}else{LOG_SCAN_BYTES} {return Err(protocol("CI download exceeds its bounded byte scan."));}
        if archive { file.write_all(&chunk).await.map_err(storage)?; stored = next; }
        else if tail {
            if chunk.len() >= limit { window.clear(); window.extend(&chunk[chunk.len() - limit..]); }
            else { let discard = (window.len() + chunk.len()).saturating_sub(limit); window.drain(..discard); window.extend(chunk.iter().copied()); }
        } else {
            let absolute = base + seen;
            let start = offset.saturating_sub(absolute).min(chunk.len() as u64) as usize;
            let count = (limit - window.len()).min(chunk.len() - start);
            window.extend(chunk[start..start + count].iter().copied());
            if window.len() == limit { seen = next; stopped = true; break; }
        }
        seen = next;
    }
    if !stopped && declared.is_some_and(|n| n != seen) { return Err(protocol("CI download ended before its declared length.")); }
    if let Some((start, end, _)) = range {
        if seen != end - start + 1 { return Err(protocol("CI partial body does not match its declared range.")); }
    }
    let actual_total = total.or_else(|| (!stopped).then_some(base + seen));
    let actual_offset = if tail { seen.saturating_sub(window.len() as u64) } else { offset };
    if !archive { let bytes = window.make_contiguous(); file.write_all(bytes).await.map_err(storage)?; stored = bytes.len() as u64; }
    file.flush().await.map_err(storage)?;
    if cancel.is_cancelled() { return Err(cancelled()); }
    Ok(DownloadReceipt { status, offset: actual_offset, bytes: stored, total: actual_total,
        truncated: !archive && (actual_offset > 0 || actual_total.is_none_or(|total| actual_offset + stored < total)), signed })
}

#[cfg(test)]
mod tests {
    use super::PrivateTempFile;

    #[test]
    fn dropped_staging_owners_defer_unlink_and_admission_until_blocking_work_runs() {
        let executor = tokio::runtime::Builder::new_current_thread().enable_all().max_blocking_threads(1).build().unwrap();
        executor.block_on(async {
            for case in ["drop", "unpolled", "abort"] {
                let directory = tempfile::tempdir().unwrap();
                let file = tempfile::NamedTempFile::new_in(directory.path()).unwrap();
                let path = file.path().to_path_buf();
                let admission = std::sync::Arc::new(tokio::sync::Semaphore::new(1));
                let permit = admission.clone().acquire_owned().await.unwrap();
                let file = PrivateTempFile::from(file).with_admission(std::sync::Arc::new(permit));
                let (entered, started) = tokio::sync::oneshot::channel();
                let (release, held) = std::sync::mpsc::channel();
                let blocker = tokio::task::spawn_blocking(move || {
                    entered.send(()).unwrap();
                    held.recv_timeout(std::time::Duration::from_secs(30)).unwrap();
                });
                started.await.unwrap();
                match case {
                    "drop" => drop(file),
                    "unpolled" => drop(async move { drop(file); }),
                    "abort" => {
                        let (entered, started) = tokio::sync::oneshot::channel();
                        let task = tokio::spawn(async move {
                            let _file = file;
                            entered.send(()).unwrap();
                            std::future::pending::<()>().await;
                        });
                        started.await.unwrap();
                        task.abort();
                        assert!(task.await.unwrap_err().is_cancelled());
                    },
                    _ => unreachable!(),
                }
                assert!(path.exists(), "{case} must not unlink on the async worker");
                assert_eq!(admission.available_permits(), 0, "{case} must retain admission through cleanup");
                release.send(()).unwrap();
                blocker.await.unwrap();
                tokio::time::timeout(std::time::Duration::from_secs(30), async {
                    let _permit = admission.acquire().await.unwrap();
                    assert!(!path.exists(), "{case} must unlink before releasing admission");
                }).await.unwrap();
            }
        });
    }
}
