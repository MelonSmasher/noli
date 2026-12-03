//! Application-owned official runtime, immutable SDK and atomic paired selection.
//! Noli offers upstream stable releases and installs only on explicit request.
//! Provenance is the release's HTTPS-published SHA-256 and npm SDK SHA-512,
//! not a vendor signature. Exact installed identities remain immutable.
//! OMP's compiled Bun hosts workers and the native SDK.
use std::io::{BufRead, BufReader as StdBufReader, Read, Write};
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::Arc;
use std::time::Duration;
use noli_adapter_omp::{LaunchCommand, Launcher, ProfileLauncher};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sha2::{Digest, Sha256, Sha512};
use base64::Engine;
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::process::Child;
use tokio::sync::{RwLock, OwnedRwLockReadGuard};
use tokio_util::sync::CancellationToken;
use crate::paths::{create_private_dir, write_atomic};
use crate::release_http::{ReleaseError, Releases};
type Result<T, E = String> = std::result::Result<T, E>;
#[cfg(feature = "qualification")]
#[path = "qualification_io.rs"]
mod qualification_io;
#[cfg(feature = "qualification")]
pub(crate) use qualification_io::Gate as QualificationGate;
const REPOSITORY: &str = "https://github.com/can1357/oh-my-pi";
/// Upstream releases Noli installs stay below this version. 19.1.0's
/// published SDK imports a module its npm package omits, so the runtime
/// exits before readiness; raise only after qualifying the next line.
const OMP_RELEASE_CEILING: semver::Version = semver::Version::new(19, 1, 0);
const BINARY_LIMIT: u64 = 512 * 1024 * 1024;
/// Largest single session log migrated in place.
const SESSION_LOG_LIMIT: u64 = 4 * 1024 * 1024 * 1024;
/// Free space left after copying state into a candidate generation.
const STATE_SPACE_RESERVE: u64 = 1024 * 1024 * 1024;
const NATIVE_FILE_LIMIT: u64 = 64 * 1024 * 1024;
const SDK_ARCHIVE_LIMIT: u64 = 128 * 1024 * 1024;
const SDK_PUBLICATION_WAIT: Duration = Duration::from_secs(300);
const SDK_PUBLICATION_POLL: Duration = Duration::from_secs(5);

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub(crate) struct BinaryRelease {
    pub version: String,
    pub asset: String,
    pub sha256: String,
}
#[derive(Debug, Clone, Serialize, Deserialize)]
pub(crate) struct Selection {
    pub format: u32,
    pub id: String,
    pub binary: BinaryRelease,
    pub bridge_version: String,
    pub bridge_commit: String,
    pub state_generation: String,
    pub previous: Option<String>,
}
#[derive(Debug, Clone)]
pub(crate) struct ProfilePaths {
    pub config_root: PathBuf,
    pub agent_dir: PathBuf,
}
#[derive(Debug, Clone)]
pub(crate) struct ManagedRuntime {
    pub directory: PathBuf,
    tool_path: Option<std::ffi::OsString>,
    /// Readers span the complete process lifetime, not just spawn().
    pub activation: Arc<RwLock<()>>,
    /// Quota-free release resolution; scripted in unit tests.
    pub(crate) releases: crate::release_http::Releases,
}

fn stable(text: &str) -> Result<String> {
    let version = semver::Version::parse(text.trim_start_matches('v')).map_err(|_| "Invalid OMP release version")?;
    if !version.pre.is_empty() || !version.build.is_empty() { return Err("OMP release is not stable".into()); }
    Ok(version.to_string())
}
/// The digest of one exact asset in upstream `sha256sum` output.
fn published_digest(sums: &str, name: &str) -> Result<String> {
    let mut found = None;
    for line in sums.lines() {
        let Some((digest, file)) = line.split_once(char::is_whitespace) else { continue; };
        if file.trim().trim_start_matches('*') != name { continue; }
        if found.replace(digest).is_some() { return Err("Official executable checksum is listed twice".into()); }
    }
    let digest = found.filter(|v| v.len() == 64 && v.bytes().all(|b| b.is_ascii_hexdigit())).ok_or("Official executable checksum is absent or malformed")?;
    Ok(digest.to_ascii_lowercase())
}
fn hex(bytes: &[u8]) -> String { bytes.iter().map(|b| format!("{b:02x}")).collect() }
fn safe_id(id: &str) -> bool { !id.is_empty() && id != "." && id != ".." && id.len() <= 128 && id.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'.') }

// The Windows path budget. OMP writes much of its state with `Bun.write`,
// which can't open a path of `MAX_PATH` (260) characters or more on Windows
// (Bun 1.4.3; its `node:fs` calls can). Every such path starts with the
// generation root and the native profile name, so both are shorter there.
// With the Unix names, OMP's daemon presence file under the default data
// folder of a user named `melon` took 252 of the 259 characters; with these,
// 196.
/// Hex digits of the digest in a native profile name, `noli-<digest>`.
const PROFILE_DIGEST_HEX: usize = if cfg!(windows) { 16 } else { 48 };
/// Whether `name` has the shape of a Noli native profile name.
fn native_profile_name(name: &str) -> bool {
    name.strip_prefix("noli-").is_some_and(|digest| digest.len() == PROFILE_DIGEST_HEX && digest.bytes().all(|byte| byte.is_ascii_hexdigit()))
}
/// A fresh state generation (and selection) identity: a UUIDv7, or on
/// Windows 12 random hex digits.
pub(crate) fn new_generation_id() -> String {
    if cfg!(windows) { uuid::Uuid::new_v4().simple().to_string()[..12].to_owned() } else { uuid::Uuid::now_v7().to_string() }
}
fn digest_file(path: &Path) -> Result<String> {
    #[cfg(test)] if let Some(directory) = path.parent() { write_gate(directory); }
    let mut file = noli_platform::fs::open(path).map_err(|_| "Private executable is missing")?;
    let mut digest = Sha256::new();
    let mut buffer = [0; 64 * 1024];
    let mut total = 0_u64;
    loop { let count = file.read(&mut buffer).map_err(|_| "Could not verify private executable")?; if count == 0 { break; }
        total += count as u64; if total > BINARY_LIMIT { return Err("Private executable exceeds size limit".into()); }
        digest.update(&buffer[..count]);
    }
    Ok(hex(&digest.finalize()))
}

/// Runtime preparation's filesystem, digest and fsync work, on the blocking
/// pool rather than an async worker (PERFORMANCE.md section 4).
async fn blocking<T: Send + 'static>(work: impl FnOnce() -> Result<T> + Send + 'static) -> Result<T> {
    tokio::task::spawn_blocking(work).await.map_err(|_| "Private runtime preparation was interrupted".to_owned())?
}

/// Hashes and writes a streamed download into `W` on the blocking pool, so
/// neither runs on an async worker. Its owner always stops it before
/// returning: [`HashedWriter::finish`] waits for the queued chunks, and
/// [`HashedWriter::discard`] (every failure or cancellation) makes it skip
/// them and waits for the write in progress. Dropping it unawaited (its
/// owner's future was dropped) also skips queued chunks; owners write to a
/// per-attempt path, so such a writer never touches another attempt's file.
struct HashedWriter<W, C> {
    chunks: Option<tokio::sync::mpsc::Sender<C>>,
    abandoned: Arc<std::sync::atomic::AtomicBool>,
    job: Option<WriterJob<W>>,
}
/// The blocking writer: its sink and the digest of everything written.
type WriterJob<W> = tokio::task::JoinHandle<Result<(W, Vec<u8>)>>;
impl<W: Write + Send + 'static, C: AsRef<[u8]> + Send + 'static> HashedWriter<W, C> {
    fn start<D: Digest + Send + 'static>(mut sink: W, failure: &'static str, #[cfg(test)] gate: PathBuf) -> Self {
        let (chunks, mut received) = tokio::sync::mpsc::channel::<C>(8);
        let abandoned = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let stop = abandoned.clone();
        let job = tokio::task::spawn_blocking(move || {
            let mut digest = D::new();
            while let Some(chunk) = received.blocking_recv() {
                #[cfg(test)] write_gate(&gate);
                if stop.load(std::sync::atomic::Ordering::SeqCst) { return Err("Download abandoned".into()); }
                digest.update(chunk.as_ref());
                sink.write_all(chunk.as_ref()).map_err(|_| failure)?;
                #[cfg(test)] written(&gate);
            }
            Ok((sink, digest.finalize().to_vec()))
        });
        Self { chunks: Some(chunks), abandoned, job: Some(job) }
    }
    /// Queues `chunk`, waiting for room unless `cancel` fires first.
    async fn send(&mut self, chunk: C, cancel: &CancellationToken, cancelled: &'static str) -> Result<()> {
        let sent = {
            let Some(chunks) = &self.chunks else { return Err("Download writer already finished".into()) };
            tokio::select! {
                biased;
                () = cancel.cancelled() => return Err(cancelled.into()),
                sent = chunks.send(chunk) => sent.is_ok(),
            }
        };
        if sent { return Ok(()); }
        // The writer stopped early; its result says why.
        Err(self.join().await.err().unwrap_or_else(|| "Download writer stopped early".into()))
    }
    /// The written sink and digest, once every queued chunk is written.
    async fn finish(mut self) -> Result<(W, Vec<u8>)> { self.join().await }
    /// Stops the writer without writing queued chunks, and waits for it.
    async fn discard(mut self) {
        self.abandoned.store(true, std::sync::atomic::Ordering::SeqCst);
        let _ = self.join().await;
    }
    async fn join(&mut self) -> Result<(W, Vec<u8>)> {
        self.chunks = None;
        let job = self.job.take().ok_or("Download writer already finished")?;
        job.await.map_err(|_| "Download write was interrupted".to_owned())?
    }
}
impl<W, C> Drop for HashedWriter<W, C> {
    fn drop(&mut self) { self.abandoned.store(true, std::sync::atomic::Ordering::SeqCst); }
}

/// Test hook: holds download writes into a directory, standing in for a stalled disk.
#[cfg(test)]
#[derive(Default)]
pub(crate) struct WriteGate {
    entered: tokio::sync::Notify,
    held: parking_lot::Mutex<bool>,
    released: parking_lot::Condvar,
    written: std::sync::atomic::AtomicUsize,
    reached: std::sync::atomic::AtomicBool,
}
#[cfg(test)]
static WRITE_GATES: std::sync::LazyLock<parking_lot::Mutex<std::collections::HashMap<PathBuf, Arc<WriteGate>>>> = std::sync::LazyLock::new(Default::default);
#[cfg(test)]
impl WriteGate {
    /// Holds every write into `directory` until [`GateHold::release`] or the
    /// hold is dropped (also on a failed assertion, so no blocking job outlives the test).
    pub(crate) fn hold(directory: &Path) -> GateHold {
        let gate = Arc::new(Self { held: parking_lot::Mutex::new(true), ..Self::default() });
        WRITE_GATES.lock().insert(directory.to_owned(), gate.clone());
        GateHold { gate, directory: directory.to_owned() }
    }
    pub(crate) fn release(&self) { *self.held.lock() = false; self.released.notify_all(); }
    pub(crate) fn written(&self) -> usize { self.written.load(std::sync::atomic::Ordering::SeqCst) }
    /// Waits until a write reached the gate.
    pub(crate) async fn entered(&self) { self.entered.notified().await }
    pub(crate) fn reached(&self) -> bool { self.reached.load(std::sync::atomic::Ordering::SeqCst) }
}
/// A registered [`WriteGate`]; dropping it releases and unregisters the gate.
#[cfg(test)]
pub(crate) struct GateHold { gate: Arc<WriteGate>, directory: PathBuf }
#[cfg(test)]
impl GateHold {
    pub(crate) fn shared(&self) -> Arc<WriteGate> { self.gate.clone() }
}
#[cfg(test)]
impl std::ops::Deref for GateHold {
    type Target = WriteGate;
    fn deref(&self) -> &WriteGate { &self.gate }
}
#[cfg(test)]
impl Drop for GateHold {
    fn drop(&mut self) {
        self.gate.release();
        let mut gates = WRITE_GATES.lock();
        if gates.get(&self.directory).is_some_and(|gate| Arc::ptr_eq(gate, &self.gate)) { gates.remove(&self.directory); }
    }
}
#[cfg(test)]
pub(crate) fn write_gate(directory: &Path) {
    let Some(gate) = WRITE_GATES.lock().get(directory).cloned() else { return };
    gate.reached.store(true, std::sync::atomic::Ordering::SeqCst);
    gate.entered.notify_one();
    let mut held = gate.held.lock();
    while *held { gate.released.wait(&mut held); }
}
#[cfg(test)]
fn written(directory: &Path) {
    if let Some(gate) = WRITE_GATES.lock().get(directory) { gate.written.fetch_add(1, std::sync::atomic::Ordering::SeqCst); }
}

/// The tool-facing Bun command must preserve users' project dotenv semantics.
/// Managed OMP alone receives --no-env-file from ProfileLauncher.
///
/// Unix: `bin/bun` is a shell script that runs `binary` with `BUN_BE_BUN=1`.
/// Windows has no shebangs, and `CreateProcess` finds only `.exe` files by
/// name without a shell, so `bin\bun.exe` is a hard link to the official
/// executable beside `bin` (`binary` once published). `BUN_BE_BUN=1` comes
/// from the environment ProfileLauncher gives managed OMP, which OMP passes
/// on to the commands it runs. A hard link is the same file, so it needs no
/// space, digest or update of its own.
pub(crate) fn prepare_bun_command(binary: &Path, bin: &Path) -> Result<()> {
    #[cfg(unix)]
    {
        let executable = binary.to_str().ok_or("Private binary path is not Unicode")?;
        let quoted = format!("'{}'", executable.replace('\'', "'\\''"));
        let source = format!("#!/bin/sh\nBUN_BE_BUN=1 exec {quoted} \"$@\"\n");
        let command = bin.join("bun");
        if noli_platform::fs::read(&command).is_ok_and(|bytes| bytes == source.as_bytes()) { return Ok(()); }
        create_private_dir(bin).map_err(|_| "Cannot prepare private nested runtime")?;
        write_atomic(&command, source.as_bytes(), 0o700).map_err(|_| "Cannot provision private embedded Bun command".into())
    }
    #[cfg(windows)]
    {
        use noli_platform::fs::FileId;
        let executable = bin.parent().zip(binary.file_name()).map(|(release, name)| release.join(name)).ok_or("Invalid private release path")?;
        let command = bin.join("bun.exe");
        let official = FileId::of_path(&executable).map_err(|_| "Private executable is missing")?;
        if FileId::of_path(&command).is_ok_and(|linked| linked == official) { return Ok(()); }
        create_private_dir(bin).map_err(|_| "Cannot prepare private nested runtime")?;
        // Linked under a fresh name, then renamed over any stale command.
        let staged = bin.join(format!("bun-{}.exe", uuid::Uuid::now_v7()));
        std::fs::hard_link(&executable, &staged).map_err(|_| "Cannot provision private embedded Bun command")?;
        std::fs::rename(&staged, &command).map_err(|_| {
            let _ = std::fs::remove_file(&staged);
            "Cannot provision private embedded Bun command".into()
        })
    }
}
/// What a Windows program needs from the environment to start, find its
/// profile and temp folders and reach the network, without any credential.
#[cfg(windows)]
const WINDOWS_SYSTEM_ENV: &[&str] = &[
    "SystemRoot", "SystemDrive", "windir", "ComSpec", "PATHEXT", "TEMP", "TMP", "USERPROFILE", "USERNAME",
    "HOMEDRIVE", "HOMEPATH", "APPDATA", "LOCALAPPDATA", "ProgramData", "ProgramFiles", "PROCESSOR_ARCHITECTURE",
    "NUMBER_OF_PROCESSORS",
];
/// The official executable's file name in a private release.
pub(crate) const OMP_EXECUTABLE: &str = if cfg!(windows) { "omp.exe" } else { "omp" };
/// Why agents can't run here: Noli selects official OMP binaries for macOS,
/// Linux and Windows only. Reported before any download.
pub(crate) const UNSUPPORTED_PLATFORM: &str = "Agents can't run on this server: Noli's dedicated Oh My Pi runtime supports macOS, Linux and Windows only. Terminals, files and folders still work.";
/// The official release asset for this machine, as named in the release's
/// `SHA256SUMS.txt`: `omp-<os>[-musl]-<arch>`, with `.exe` on Windows.
pub(crate) fn platform_asset() -> Result<String> {
    let os = match std::env::consts::OS { "macos" => "darwin", "linux" => "linux", "windows" => "windows", _ => return Err(UNSUPPORTED_PLATFORM.into()) };
    let arch = match std::env::consts::ARCH { "aarch64" => "arm64", "x86_64" => "x64", _ => return Err("No official OMP binary for this architecture".into()) };
    let libc = if cfg!(target_env = "musl") { "-musl" } else { "" };
    let extension = if cfg!(windows) { ".exe" } else { "" };
    Ok(format!("omp-{os}{libc}-{arch}{extension}"))
}
fn client_builder() -> reqwest::ClientBuilder {
    reqwest::Client::builder().https_only(true).connect_timeout(Duration::from_secs(15)).timeout(Duration::from_secs(600)).user_agent("Noli-private-OMP")
}
fn sdk_client() -> Result<reqwest::Client> {
    client_builder().redirect(reqwest::redirect::Policy::none()).build().map_err(|_| "Could not initialize official SDK downloads".into())
}
/// npm's abbreviated package document: every version, about a seventh of the full one.
fn sdk_versions_client() -> Result<reqwest::Client> {
    let accept = reqwest::header::HeaderValue::from_static("application/vnd.npm.install-v1+json");
    client_builder().redirect(reqwest::redirect::Policy::none()).default_headers([(reqwest::header::ACCEPT, accept)].into_iter().collect())
        .build().map_err(|_| "Could not initialize official SDK downloads".into())
}
/// The newest stable version below [`OMP_RELEASE_CEILING`] in npm's version list.
fn newest_supported(document: &Value) -> Result<String> {
    document["versions"].as_object().ok_or("Invalid official release metadata")?.keys()
        .filter_map(|version| semver::Version::parse(version).ok())
        .filter(|version| version.pre.is_empty() && version.build.is_empty() && *version < OMP_RELEASE_CEILING)
        .max().map(|version| version.to_string()).ok_or_else(|| "No supported official OMP release".into())
}
fn client() -> Result<reqwest::Client> {
    client_builder()
        .redirect(reqwest::redirect::Policy::custom(|attempt| {
            if attempt.previous().len() >= 4 || attempt.url().scheme() != "https" || !matches!(attempt.url().host_str(), Some("github.com" | "release-assets.githubusercontent.com" | "objects.githubusercontent.com" | "registry.npmjs.org")) {
                attempt.error("Unsafe release redirect")
            } else { attempt.follow() }
        })).build().map_err(|_| "Could not initialize official runtime downloads".into())
}
async fn bounded_json(releases: &Releases, client: &reqwest::Client, url: &str) -> Result<Value, ReleaseError> {
    let response = crate::release_http::check_status(url, releases.get(client, url).await?)?;
    let bytes = crate::release_http::body(url, response, 4 * 1024 * 1024).await?;
    serde_json::from_slice(&bytes).map_err(|_| "Invalid official release metadata".into())
}
/// The exact-version SDK tarball and its SHA-512, frozen at release resolution.
fn sdk_archive_identity<'a>(metadata: &'a Value, version: &str, pinned: &str) -> Result<(&'a str, [u8; 64])> {
    if stable(version)? != version || metadata["name"] != "@oh-my-pi/pi-coding-agent" || metadata["version"] != version {
        return Err("Official exact-version native SDK identity mismatch".into());
    }
    let tarball = metadata["dist"]["tarball"].as_str().ok_or("Official SDK tarball missing")?;
    if tarball != format!("https://registry.npmjs.org/@oh-my-pi/pi-coding-agent/-/pi-coding-agent-{version}.tgz") {
        return Err("Unexpected official SDK package URL".into());
    }
    let integrity = metadata["dist"]["integrity"].as_str().ok_or("Official SDK requires SHA-512 integrity")?;
    if integrity != pinned { return Err("Official SDK integrity changed after release resolution".into()); }
    let integrity = integrity.strip_prefix("sha512-").ok_or("Official SDK requires SHA-512 integrity")?;
    let mut expected = [0; 64];
    if base64::engine::general_purpose::STANDARD.decode_slice(integrity, &mut expected).map_err(|_| "Invalid official SDK integrity")? != expected.len() {
        return Err("Invalid official SDK integrity".into());
    }
    Ok((tarball, expected))
}

async fn sdk_archive_response<Request, ResponseFuture, E>(tarball: &str, cancel: &CancellationToken, mut request: Request) -> Result<reqwest::Response, ReleaseError>
where
    Request: FnMut() -> ResponseFuture,
    ResponseFuture: Future<Output = std::result::Result<reqwest::Response, E>>,
{
    // npm can advertise an exact version before its CDN serves the tarball:
    // 18.8.7's canonical archive returned 404 while its metadata returned 200.
    // Wait only for that publication race, on the same URL and pinned digest.
    let deadline = tokio::time::Instant::now() + SDK_PUBLICATION_WAIT;
    let pending = "Official SDK archive publication pending (HTTP 404); previous runtime retained. Retry the update after npm finishes publishing";
    let mut unpublished = false;
    loop {
        if tokio::time::Instant::now() >= deadline { return Err(pending.into()); }
        let response = tokio::select! {
            biased;
            () = cancel.cancelled() => return Err("Official SDK preparation cancelled".into()),
            response = tokio::time::timeout_at(deadline, request()) => match response {
                Ok(response) => response.map_err(|_| "Official SDK archive unavailable")?,
                Err(_) => return Err(if unpublished { pending } else { "Official SDK archive unavailable" }.into()),
            },
        };
        if response.url().as_str() != tarball { return Err("Unexpected official SDK archive response URL".into()); }
        if response.status() != reqwest::StatusCode::NOT_FOUND {
            // Refusals keep their status and any rate-limit reset, so a
            // rate-limited installation retries by itself after it.
            if !response.status().is_success() {
                let status = response.status().as_u16();
                return Err(crate::release_http::check_status(tarball, response).err().unwrap_or_else(|| format!("Official SDK archive refused (HTTP {status})").into()));
            }
            return Ok(response);
        }
        unpublished = true;
        drop(response);
        tokio::select! {
            biased;
            () = cancel.cancelled() => return Err("Official SDK preparation cancelled".into()),
            () = tokio::time::sleep_until((tokio::time::Instant::now() + SDK_PUBLICATION_POLL).min(deadline)) => {},
        }
    }
}

/// Streams the archive into a per-attempt temporary file beside `archive` and
/// renames it over `archive` only once verified and synced, so a retry never
/// shares a file with an earlier attempt.
pub(crate) async fn save_npm_archive(mut response: reqwest::Response, archive: &Path, expected: &[u8; 64], cancel: &CancellationToken, byte_limit: u64) -> Result<()> {
    let directory = archive.parent().ok_or("Invalid package archive path")?.to_owned();
    let staged = blocking({ let directory = directory.clone(); move || tempfile::NamedTempFile::new_in(directory).map_err(|_| "Cannot stage package archive".into()) }).await?;
    let mut writer = HashedWriter::start::<Sha512>(staged, "Cannot persist package archive", #[cfg(test)] directory);
    let streamed: Result<()> = async {
        let mut count = 0_u64;
        loop {
            let chunk = tokio::select! {
                biased;
                () = cancel.cancelled() => return Err("Package download cancelled".into()),
                chunk = response.chunk() => chunk.map_err(|_| "Package archive interrupted")?,
            };
            let Some(chunk) = chunk else { return Ok(()) };
            count += chunk.len() as u64; if count > byte_limit { return Err("Package archive exceeds transfer limit".into()); }
            writer.send(chunk, cancel, "Package download cancelled").await?;
        }
    }.await;
    if let Err(error) = streamed { writer.discard().await; return Err(error); }
    let (staged, digest) = writer.finish().await?;
    if digest.as_slice() != expected.as_slice() { return Err("Package archive checksum mismatch".into()); }
    let archive = archive.to_owned();
    blocking(move || {
        staged.as_file().sync_all().map_err(|_| "Cannot persist verified package archive")?;
        staged.persist(archive).map(drop).map_err(|_| "Cannot persist verified package archive".into())
    }).await
}

async fn download_sdk_archive(releases: &Releases, client: &reqwest::Client, metadata: &Value, version: &str, pinned: &str, archive: &Path, cancel: &CancellationToken) -> Result<(), ReleaseError> {
    let (tarball, expected) = sdk_archive_identity(metadata, version, pinned)?;
    let response = sdk_archive_response(tarball, cancel, || releases.get(client, tarball)).await?;
    Ok(save_npm_archive(response, archive, &expected, cancel, SDK_ARCHIVE_LIMIT).await?)
}
/// Historical import metadata is read only: it still pins cleanup references
/// and blocks generation activation until an operator reconciles pending state.
pub(crate) fn historical_import_profile(value: &Value, journal: bool) -> Result<&str> {
    let preview = if journal {
        if !matches!(value["format"].as_u64(), Some(1 | 2))
            || value["id"].as_str().is_none_or(|id| uuid::Uuid::parse_str(id).is_err())
            || !matches!(value["phase"].as_str(), Some("prepared" | "copying" | "copied_needs_native_resume_validation" | "published" | "cancelled")) {
            return Err("Unrecognized historical native import journal; operator recovery required".into());
        }
        &value["preview"]
    } else { value };
    if preview["format"] != 1 {
        return Err("Unsupported historical native import preview; operator recovery required".into());
    }
    preview["profile_id"].as_str().filter(|profile| !profile.is_empty())
        .ok_or_else(|| "Unrecognized historical native import profile; operator recovery required".into())
}

impl ManagedRuntime {
    #[cfg(test)]
    pub(crate) fn new(data: &Path) -> Self { Self::with_tool_path(data, None) }
    pub(crate) fn with_tool_path(data: &Path, tool_path: Option<std::ffi::OsString>) -> Self {
        Self { directory: data.join("managed-omp"), activation: Arc::new(RwLock::new(())), tool_path, releases: Releases::default() }
    }
    pub(crate) fn selection(&self) -> Result<Selection> {
        // Before the selection: on an unsupported platform there will never
        // be one, so "preparing" would be wrong.
        platform_asset()?;
        let path = self.directory.join("active.json");
        let metadata = std::fs::symlink_metadata(&path).map_err(|_| "Private OMP is preparing; connect and retry")?;
        if !metadata.is_file() || metadata.len() > 64 * 1024 { return Err("Invalid private OMP selection".into()); }
        let selected: Selection = serde_json::from_slice(&noli_platform::fs::read(path).map_err(|_| "Cannot read private selection")?).map_err(|_| "Invalid private selection")?;
        if selected.format != 1 || !safe_id(&selected.id) || !safe_id(&selected.state_generation) || stable(&selected.binary.version)? != selected.binary.version
            || selected.binary.asset != platform_asset()? || selected.binary.sha256.len() != 64 || !selected.binary.sha256.bytes().all(|b| b.is_ascii_hexdigit())
            || selected.bridge_commit.len() != 40 || !selected.bridge_commit.bytes().all(|b| b.is_ascii_hexdigit()) || stable(&selected.bridge_version)? != selected.bridge_version {
            return Err("Invalid private OMP selection identity".into());
        }
        if !self.binary_path(&selected.binary).is_file() || !self.state_root(&selected).is_dir() { return Err("Private OMP selection is incomplete; retry preparation".into()); }
        self.verify_cached_binary(&selected.binary)?;
        Ok(selected)
    }
    pub(crate) fn binary_path(&self, release: &BinaryRelease) -> PathBuf {
        self.directory.join("releases").join(format!("{}-{}-{}", release.version, release.asset, release.sha256)).join(OMP_EXECUTABLE)
    }
    pub(crate) fn state_root(&self, selected: &Selection) -> PathBuf { self.directory.join("generations").join(&selected.state_generation).join("root") }
    /// Never silently activate past an interrupted import from an older build.
    /// No import is resumed, cancelled or rewritten by this compatibility guard.
    pub(crate) fn require_completed_historical_imports(&self) -> Result<()> {
        let entries = match std::fs::read_dir(self.directory.join("migrations")) {
            Ok(entries) => entries,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(()),
            Err(_) => return Err("Cannot read historical native import recovery state".into()),
        };
        for entry in entries {
            let path = entry.map_err(|_| "Cannot inspect historical native import recovery state")?.path();
            if path.extension().is_none_or(|extension| extension != "json") { continue; }
            let value: Value = serde_json::from_slice(&bounded_read(&path)?)
                .map_err(|_| "Invalid historical native import recovery state")?;
            historical_import_profile(&value, true)?;
            if !matches!(value["phase"].as_str(), Some("published" | "cancelled")) {
                return Err("Update prepared; a historical native profile import is incomplete. Reconcile its saved journal and native state manually before activation.".into());
            }
        }
        Ok(())
    }
    pub(crate) fn native_profile(id: &str) -> String { format!("noli-{}", &hex(&Sha256::digest(id.as_bytes()))[..PROFILE_DIGEST_HEX]) }
    pub(crate) fn profile_paths(&self, id: &str) -> Result<ProfilePaths> {
        let root = self.state_root(&self.selection()?);
        Ok(Self::paths_at(&root, id))
    }
    pub(crate) fn paths_at(root: &Path, id: &str) -> ProfilePaths {
        let config_root = root.join("profiles").join(Self::native_profile(id));
        ProfilePaths { agent_dir: config_root.join("agent"), config_root }
    }
    /// Bundled skills are best effort: a failure keeps the previous generation and never fails a launch.
    /// `sdk_package` is the release's `@oh-my-pi/pi-coding-agent` package, whose
    /// prompt keys the routing hints seeded so the skills never cost a model request.
    pub(crate) fn refresh_bundled_skills(&self, agent: &Path, sdk_package: &Path) {
        if let Err(error) = crate::bundled_skills::ensure_bundled_skills(agent, Some(&self.directory.join("generations"))) {
            crate::native_control::warn_limited("skills.bundled", &error, "bundled skills were not refreshed; the previous generation stays active");
        }
        if let Err(error) = crate::bundled_skills::seed_routing_hints(agent, sdk_package) {
            crate::native_control::warn_limited("skills.bundled.hints", &error, "bundled skill hints were not seeded; OMP asks its model for them once");
        }
    }
    pub(crate) fn launcher(&self, id: &str, base: Arc<dyn Launcher>, overlays: Vec<PathBuf>, sdk: bool) -> Result<Arc<dyn Launcher>> {
        self.selection()?;
        Ok(Arc::new(ManagedLauncher { managed: self.clone(), id: id.into(), base, overlays, sdk }))
    }
    pub(crate) async fn snapshot_launcher(&self, id: &str, base: Arc<dyn Launcher>, overlays: Vec<PathBuf>, sdk: bool) -> Result<(ProfilePaths, PathBuf, Arc<dyn Launcher>)> {
        let lease = Arc::new(self.activation.clone().read_owned().await);
        let (selected, root, paths) = self.prepare_snapshot(id, lease.clone()).await?;
        let sdk_package = self.binary_path(&selected.binary).parent().ok_or("Invalid native release")?.join("sdk/node_modules/@oh-my-pi/pi-coding-agent");
        let launcher = Arc::new(PinnedLauncher { inner: ProfileLauncher { launcher: base, binary: self.binary_path(&selected.binary), sdk_root: sdk_package.clone(), root, profile: Self::native_profile(id), config_files: overlays, tool_path: self.tool_path.clone(), sdk }, lease });
        Ok((paths, sdk_package, launcher))
    }
    pub(crate) async fn snapshot_launchers(&self, id: &str, base: Arc<dyn Launcher>, overlays: Vec<PathBuf>) -> Result<(ProfilePaths, PathBuf, Arc<dyn Launcher>, Arc<dyn Launcher>)> {
        let lease = Arc::new(self.activation.clone().read_owned().await);
        let (selected, root, paths) = self.prepare_snapshot(id, lease.clone()).await?;
        let package = self.binary_path(&selected.binary).parent().ok_or("Invalid private release")?.join("sdk/node_modules/@oh-my-pi/pi-coding-agent");
        let make = |sdk| -> Arc<dyn Launcher> { Arc::new(PinnedLauncher { inner: ProfileLauncher { launcher: base.clone(), binary: self.binary_path(&selected.binary), sdk_root: package.clone(), root: root.clone(), profile: Self::native_profile(id), config_files: overlays.clone(), tool_path: self.tool_path.clone(), sdk }, lease: lease.clone() }) };
        let sdk_launcher = make(true);
        let cli_launcher = make(false);
        Ok((paths, package, sdk_launcher, cli_launcher))
    }
    /// Selection parsing, the first executable digest (a full read of a large
    /// binary) and profile directory preparation run on the blocking pool. The
    /// job owns a share of the caller's activation lease until it finishes.
    async fn prepare_snapshot(&self, id: &str, lease: Arc<OwnedRwLockReadGuard<()>>) -> Result<(Selection, PathBuf, ProfilePaths)> {
        let (managed, id) = (self.clone(), id.to_owned());
        noli_adapter_omp::run_preparation(lease, move || -> Result<(Selection, PathBuf, ProfilePaths)> {
            managed.require_recovered()?;
            let selected = managed.selection()?;
            let root = managed.state_root(&selected);
            let paths = Self::paths_at(&root, &id);
            #[cfg(test)] write_gate(&paths.agent_dir);
            create_private_dir(&paths.agent_dir).map_err(|_| "Cannot prepare private native profile")?;
            crate::bundled_agents::ensure_bundled_agents(&paths.agent_dir)?;
            managed.refresh_bundled_skills(&paths.agent_dir, &managed.binary_path(&selected.binary).with_file_name("sdk/node_modules/@oh-my-pi/pi-coding-agent"));
            let sentinel = paths.agent_dir.join("noli-empty.yml");
            if !sentinel.exists() { write_atomic(&sentinel, b"{}\n", 0o600).map_err(|_| "Cannot prepare private native overlay")?; }
            Ok((selected, root, paths))
        }).await.map_err(|_| "Private runtime preparation was interrupted".to_owned())?
    }
    /// Verified selection from async contexts; the first call per executable
    /// identity hashes the binary, so it runs on the blocking pool.
    pub(crate) async fn selection_async(&self) -> Result<Selection> {
        let managed = self.clone();
        tokio::task::spawn_blocking(move || managed.selection()).await.map_err(|_| "Private runtime selection was interrupted".to_owned())?
    }
    fn require_recovered(&self) -> Result<()> {
        match noli_platform::fs::read(self.directory.join("activation.json")) {
            Ok(bytes) if bytes != b"null" => Err("Private activation binding recovery is pending; retry preparation".into()),
            Ok(_) => Ok(()),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(()),
            Err(_) => Err("Private activation recovery journal cannot be read".into()),
        }
    }
    pub(crate) fn candidate_launcher(&self, binary: &BinaryRelease, root: &Path, id: &str, base: Arc<dyn Launcher>, sdk: bool) -> Arc<dyn Launcher> {
        Arc::new(ProfileLauncher { launcher: base, binary: self.binary_path(binary), sdk_root: self.binary_path(binary).with_file_name("sdk/node_modules/@oh-my-pi/pi-coding-agent"), root: root.into(), profile: Self::native_profile(id), config_files: vec![], tool_path: self.tool_path.clone(), sdk })
    }
    #[cfg(test)]
    pub(crate) fn fixture_binary(&self) -> Result<BinaryRelease> {
        let pins = self.releases.pins();
        let asset = platform_asset()?;
        let sha256 = pins.omp_assets.iter().find(|(name, _)| *name == asset).map(|(_, digest)| digest.to_string()).ok_or("Missing fixture asset")?;
        Ok(BinaryRelease { version: pins.omp_version.into_owned(), asset, sha256 })
    }
    /// The latest upstream stable release, or the newest one below
    /// [`OMP_RELEASE_CEILING`] once upstream has moved past it.
    pub(crate) async fn latest_version(&self) -> Result<String, ReleaseError> {
        platform_asset()?;
        let latest = stable(&self.releases.latest_stable_tag(REPOSITORY).await?)?;
        if semver::Version::parse(&latest).map_err(|_| "Invalid OMP release version")? < OMP_RELEASE_CEILING { return Ok(latest); }
        let document = bounded_json(&self.releases, &sdk_versions_client()?, "https://registry.npmjs.org/@oh-my-pi/pi-coding-agent").await?;
        newest_supported(&document).map_err(Into::into)
    }
    async fn latest_release(&self) -> Result<(BinaryRelease, String), ReleaseError> {
        let asset = platform_asset()?;
        let version = self.latest_version().await?;
        let client = client()?;
        let url = format!("{REPOSITORY}/releases/download/v{version}/SHA256SUMS.txt");
        let response = crate::release_http::check_status(&url, self.releases.get(&client, &url).await?)?;
        let sums = crate::release_http::body(&url, response, 256 * 1024).await?;
        let sums = std::str::from_utf8(&sums).map_err(|_| "Invalid OMP checksums")?;
        let sha256 = published_digest(sums, &asset)?;
        let metadata = bounded_json(&self.releases, &sdk_client()?, &format!("https://registry.npmjs.org/@oh-my-pi/pi-coding-agent/{version}")).await?;
        let integrity = metadata["dist"]["integrity"].as_str().ok_or("Official SDK integrity missing")?;
        sdk_archive_identity(&metadata, &version, integrity)?;
        Ok((BinaryRelease { version, asset, sha256 }, integrity.to_owned()))
    }
    /// Resolve and verify the current upstream stable release before staging.
    /// `downloading` hears its exact version; existing processes remain intact.
    pub(crate) async fn prepare_binary(&self, cancel: &CancellationToken, downloading: impl FnOnce(&str)) -> Result<BinaryRelease, ReleaseError> {
        let (binary, sdk_integrity) = tokio::select! {
            biased;
            () = cancel.cancelled() => return Err("Runtime download cancelled".into()),
            release = self.latest_release() => release?,
        };
        if let Ok(selected) = self.selection_async().await {
            let installed = semver::Version::parse(&selected.binary.version).map_err(|_| "Invalid installed OMP version")?;
            let latest = semver::Version::parse(&binary.version).map_err(|_| "Invalid upstream OMP version")?;
            if installed > latest { return Ok(selected.binary); }
            if installed == latest && selected.binary != binary { return Err("Upstream changed the installed OMP release identity; previous runtime retained".into()); }
        }
        let url = format!("{REPOSITORY}/releases/download/v{}/{}", binary.version, binary.asset);
        downloading(&binary.version);
        let client = client()?;
        let destination = self.binary_path(&binary);
        // Re-verifying a cached executable digests the whole binary: blocking pool.
        let cached = {
            let (directory, destination, expected) = (self.directory.clone(), destination.clone(), binary.sha256.clone());
            blocking(move || {
                create_private_dir(&directory).map_err(|_| "Cannot create private runtime storage")?;
                if !(destination.is_file() && digest_file(&destination)? == expected) { return Ok(None); }
                Ok(Some(destination.parent().is_some_and(|p| p.join("sdk-ready.json").is_file())))
            }).await?
        };
        if let Some(sdk_ready) = cached {
            if !sdk_ready { self.prepare_sdk(&binary, &sdk_integrity, cancel).await?; }
            blocking(move || prepare_bun_command(&destination, &destination.parent().ok_or("Invalid private release path")?.join("bin"))).await?;
            return Ok(binary);
        }
        let staging = self.directory.join("staging").join(uuid::Uuid::now_v7().to_string());
        let file = {
            let staging = staging.clone();
            blocking(move || {
                create_private_dir(&staging).map_err(|_| "Cannot stage private executable")?;
                noli_platform::fs::PrivateOpenOptions::new().write(true).create_new(true).executable(true).open(staging.join(OMP_EXECUTABLE)).map_err(|_| "Cannot stage official executable".into())
            }).await?
        };
        let mut response = tokio::select! { value = self.releases.get(&client, &url) => crate::release_http::check_status(&url, value?)?, () = cancel.cancelled() => return Err("Runtime download cancelled".into()) };
        let expected = response.content_length();
        if expected.is_some_and(|size| size == 0 || size > BINARY_LIMIT) { return Err("Official OMP binary exceeds transfer limit".into()); }
        // The staging directory is per attempt; the writer is stopped before any return.
        let mut writer = HashedWriter::start::<Sha256>(file, "Cannot save private executable", #[cfg(test)] staging.clone());
        let streamed: Result<u64> = async {
            let mut count = 0_u64;
            loop {
                let chunk = tokio::select! { value = response.chunk() => value.map_err(|_| "Official executable download interrupted")?, () = cancel.cancelled() => return Err("Runtime download cancelled".into()) };
                let Some(chunk) = chunk else { return Ok(count) };
                count += chunk.len() as u64;
                if expected.is_some_and(|size| count > size) || count > BINARY_LIMIT { return Err("Official executable download exceeds expected size".into()); }
                writer.send(chunk, cancel, "Runtime download cancelled").await?;
            }
        }.await;
        let count = match streamed { Ok(count) => count, Err(error) => { writer.discard().await; return Err(error.into()); } };
        let (file, digest) = writer.finish().await?;
        if expected.is_some_and(|size| count != size) || hex(&digest) != binary.sha256 { return Err("Official executable checksum or size mismatch; previous runtime retained".into()); }
        let directory = self.directory.clone();
        blocking(move || {
            file.sync_all().map_err(|_| "Cannot persist private executable")?;
            // Linux rejects exec while any writable handle to the binary is open.
            drop(file);
            let release_dir = destination.parent().ok_or("Invalid private release path")?;
            prepare_bun_command(&destination, &staging.join("bin"))?;
            create_private_dir(release_dir.parent().ok_or("Invalid private release path")?).map_err(|_| "Cannot create private releases")?;
            if release_dir.exists() {
                std::fs::rename(release_dir, directory.join("staging").join(format!("corrupt-{}", uuid::Uuid::now_v7()))).map_err(|_| "Cannot quarantine incomplete release")?;
            }
            std::fs::rename(&staging, release_dir).map_err(|_| "Cannot publish verified executable cache".into())
        }).await?;
        self.prepare_sdk(&binary, &sdk_integrity, cancel).await?;
        Ok(binary)
    }
    /// `integrity` is the exact npm SHA-512 observed during release resolution.
    async fn prepare_sdk(&self, binary: &BinaryRelease, integrity: &str, cancel: &CancellationToken) -> Result<(), ReleaseError> {
        let sdk = self.binary_path(binary).parent().ok_or("Invalid binary release")?.join("sdk");
        blocking({ let sdk = sdk.clone(); move || create_private_dir(&sdk).map_err(|_| "Cannot create official SDK storage".into()) }).await?;
        let client = sdk_client()?;
        let metadata_url = format!("https://registry.npmjs.org/@oh-my-pi/pi-coding-agent/{}", binary.version);
        let metadata = tokio::select! {
            biased;
            () = cancel.cancelled() => return Err("Official SDK preparation cancelled".into()),
            metadata = bounded_json(&self.releases, &client, &metadata_url) => metadata?,
        };
        download_sdk_archive(&self.releases, &client, &metadata, &binary.version, integrity, &sdk.join("official-package.tgz"), cancel).await?;
        let manifest = serde_json::to_vec(&json!({"private":true,"dependencies":{"@oh-my-pi/pi-coding-agent":"file:./official-package.tgz","ajv":"^8.17.1"}})).map_err(|_| "Cannot encode SDK manifest")?;
        let root = sdk.join("identity");
        blocking({ let (sdk, root) = (sdk.clone(), root.clone()); move || {
            write_atomic(&sdk.join("package.json"), &manifest, 0o600).map_err(|_| "Cannot persist SDK manifest")?;
            create_private_dir(&root).map_err(|_| "Cannot prepare SDK identity".into())
        }}).await?;
        let base: Arc<dyn Launcher> = Arc::new(noli_adapter_omp::LocalLauncher::default());
        let launcher = self.candidate_launcher(binary, &root, "sdk-preparation", base, true);
        // Installation precedes the SDK dotenv preload. No SDK code or package
        // scripts run here, and no ambient credentials enter the installer.
        let mut installer = tokio::process::Command::new(self.binary_path(binary));
        let install_args = ["--no-env-file", "install", "--ignore-scripts", "--no-progress", "--registry=https://registry.npmjs.org"];
        installer.args(install_args)
            .current_dir(&sdk).env_clear().env("BUN_BE_BUN", "1")
            .env("HOME", crate::paths::home_dir().ok_or("HOME is not set")?)
            .env("PATH", self.tool_path.clone().or_else(|| std::env::var_os("PATH")).unwrap_or_default())
            .stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::piped()).kill_on_drop(true);
        // Windows programs need the system folders (Winsock reads SystemRoot),
        // temp folders and the profile; none of these carries a credential.
        #[cfg(windows)]
        for key in WINDOWS_SYSTEM_ENV {
            if let Some(value) = std::env::var_os(key) { installer.env(key, value); }
        }
        let child = noli_adapter_omp::spawn_with_text_busy_retry(&mut installer).await.map_err(|_| "Official SDK installer could not start")?;
        let install = child_output(child, NativeCommand::new(&self.binary_path(binary), &install_args.map(String::from)), Duration::from_secs(600), 256*1024);
        tokio::pin!(install);
        // Walking the installed tree (thousands of entries) runs on the blocking pool.
        // While the installer runs it still renames and removes its own files, so an
        // entry that vanishes mid-walk is skipped; the final walk below is strict.
        let validate = |sdk: PathBuf, settled: bool| blocking(move || validate_sdk_tree(&sdk, &sdk, &mut 0, &mut 0, &mut std::collections::HashSet::new(), 0, settled));
        loop {
            tokio::select! {
                result=&mut install=>{ result?; break; },
                ()=cancel.cancelled()=>return Err("SDK preparation cancelled".into()),
                ()=tokio::time::sleep(Duration::from_millis(500))=>validate(sdk.clone(), false).await?,
            }
        }
        validate(sdk.clone(), true).await?;
        let package = sdk.join("node_modules/@oh-my-pi/pi-coding-agent");
        let manifest = package.join("package.json");
        let actual: Value = serde_json::from_slice(&blocking(move || noli_platform::fs::read(manifest).map_err(|_| "Official native SDK installation missing".into())).await?)
            .map_err(|_| "Invalid official SDK manifest")?;
        if actual["version"] != binary.version { return Err("Native SDK version does not match official executable".into()); }
        let script = "const sdk=process.env.NOLI_OMP_SDK;const {setTransports}=await import(Bun.resolveSync('@oh-my-pi/pi-utils/logger',sdk));setTransports({file:false,console:false});await import(sdk+'/src/config/all-settings.ts');await import(sdk+'/src/config/registry.ts');console.log(JSON.stringify({bun:Bun.version,ok:true}))";
        // Nothing reads this one-off identity's transpiler cache again, and on
        // Windows writing it (about 500 files) took the check from 8 s to 25 s
        // on an idle laptop and past its minute under load.
        let env = vec![("NOLI_OMP_SDK".into(), package.to_string_lossy().into()), ("BUN_RUNTIME_TRANSPILER_CACHE_PATH".into(), "0".into())];
        let command = LaunchCommand { binary: None, args: vec!["--eval".into(),script.into()], working_dir: sdk.clone(), env, env_remove: vec![] };
        let described = NativeCommand::new(&self.binary_path(binary), &command.args);
        // Direct launch because output() deliberately accepts no secret environment.
        // ProfileLauncher inserts --no-env-file for embedded Bun execution.
        let child = launcher.launch(command).await.map_err(|_| "Embedded runtime cannot import native settings SDK")?;
        let value = child_output(child, described, Duration::from_secs(60), 64*1024).await?;
        let value: Value = serde_json::from_slice(&value).map_err(|_| "Embedded SDK runtime returned invalid proof")?;
        let bun = value["bun"].as_str().ok_or("Embedded runtime did not report Bun version")?;
        let engine = metadata["engines"]["bun"].as_str().ok_or("Official SDK lacks Bun engine requirement")?;
        if !semver::VersionReq::parse(engine).map_err(|_| "Unsupported SDK Bun engine requirement")?.matches(&semver::Version::parse(bun).map_err(|_| "Invalid embedded Bun version")?) { return Err("Official executable embedded Bun does not satisfy native SDK requirements".into()); }
        let proof = serde_json::to_vec(&json!({"version":binary.version,"bun":bun,"integrity":metadata["dist"]["integrity"]})).map_err(|_| "Cannot encode SDK proof")?;
        let ready = sdk.parent().ok_or("Invalid SDK path")?.join("sdk-ready.json");
        blocking(move || write_atomic(&ready, &proof, 0o600).map_err(|_| "Cannot persist native SDK proof".into())).await?;
        Ok(())
    }
    /// A candidate gets a separate state generation. Failed upstream migrations
    /// cannot corrupt the still-selected generation; no automatic post-work rollback.
    /// A failed copy removes the partial generation it created. The bound is free
    /// storage, not a fixed size: session history grows with use.
    pub(crate) fn stage_state(&self, generation: &str) -> Result<PathBuf> {
        if !safe_id(generation) { return Err("Invalid state generation".into()); }
        #[cfg(test)] write_gate(&self.directory);
        let old = match self.selection() {
            Ok(old) => Some(self.state_root(&old)),
            Err(error) if self.directory.join("active.json").exists() => return Err(error),
            Err(_) => None,
        };
        let generation = self.directory.join("generations").join(generation);
        let fresh = !generation.exists();
        let root = generation.join("root");
        create_private_dir(&root).map_err(|_| "Cannot protect private mutable state")?;
        let Some(old) = old else { return Ok(root) };
        let staged = measure_state(&old).and_then(|needed| {
            let available = fs2::available_space(&root).map_err(|_| "Cannot measure free storage for state protection")?;
            if needed.saturating_add(STATE_SPACE_RESERVE) > available {
                return Err(format!("Protecting OMP state needs {} free but only {} is available; free storage and retry", gib(needed.saturating_add(STATE_SPACE_RESERVE)), gib(available)));
            }
            copy_state(&old, &root)
        });
        if let Err(error) = staged {
            if fresh { let _ = std::fs::remove_dir_all(&generation); }
            return Err(error);
        }
        Ok(root)
    }
    /// Stages candidate generation `generation` for activation: copies the
    /// selected state (one fsync per file), prepares its private data root and
    /// rewrites references owned by `old_root`. The tree work runs on the
    /// blocking pool, never on an async worker (PERFORMANCE.md section 4).
    pub(crate) async fn stage_generation(&self, generation: String, old_root: Option<PathBuf>) -> Result<PathBuf> {
        let managed = self.clone();
        blocking(move || {
            let root = managed.stage_state(&generation)?;
            // The official binary extracts its native addon into
            // $XDG_DATA_HOME/omp/natives only when that directory exists, and
            // otherwise into the system ~/.omp/natives. Keep it private.
            create_private_dir(&root.join("xdg/data/omp")).map_err(|_| "Cannot prepare private runtime data")?;
            if let Some(old) = &old_root { rewrite_owned_references(&root, old, &root)?; }
            Ok(root)
        }).await
    }
    pub(crate) fn publish(&self, selected: &Selection) -> Result<()> {
        create_private_dir(&self.directory.join("selections")).map_err(|_| "Cannot save release history")?;
        let bytes = serde_json::to_vec(selected).map_err(|_| "Cannot encode paired selection")?;
        write_atomic(&self.directory.join("selections").join(format!("{}.json", selected.id)), &bytes, 0o600).map_err(|_| "Cannot retain selected release history")?;
        write_atomic(&self.directory.join("active.json"), &bytes, 0o600).map_err(|_| "Cannot activate paired runtime")?;
        noli_platform::fs::sync_dir(&self.directory).map_err(|_| "Cannot persist activation directory".into())
    }
    /// Storage retention: keeps the selected generation and release plus the
    /// previous selection's (one manual rollback point) and removes every other
    /// generation, including failed candidates. Other releases go only when
    /// `releases` (after a successful activation), so a retried failure
    /// reuses its download. Callers hold the install admission, so nothing is
    /// being prepared, and run this on the blocking pool; launches after
    /// publication use only the selection. Skipped while an activation journal
    /// awaits recovery. Returns the number of trees removed.
    pub(crate) fn prune_retained(&self, releases: bool) -> Result<usize> {
        match noli_platform::fs::read(self.directory.join("activation.json")) {
            Ok(journal) if journal.trim_ascii() == b"null" => {},
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {},
            _ => return Ok(0),
        }
        if !self.directory.join("active.json").exists() { return Ok(0); }
        let active = self.selection()?;
        let mut kept = vec![active.clone()];
        if let Some(previous) = &active.previous {
            if !safe_id(previous) { return Err("Invalid previous OMP selection".into()); }
            let path = self.directory.join("selections").join(format!("{previous}.json"));
            let bytes = noli_platform::fs::read(&path).map_err(|_| "Cannot read previous OMP selection; retaining all state")?;
            kept.push(serde_json::from_slice(&bytes).map_err(|_| "Invalid previous OMP selection; retaining all state")?);
        }
        let generations: Vec<_> = kept.iter().map(|selected| selected.state_generation.clone()).collect();
        let binaries: Vec<_> = kept.iter().filter_map(|selected| self.binary_path(&selected.binary).parent().and_then(Path::file_name).map(ToOwned::to_owned)).collect();
        let mut removed = remove_unretained(&self.directory.join("generations"), |name| generations.iter().any(|kept| kept.as_str() == name));
        if releases { removed += remove_unretained(&self.directory.join("releases"), |name| binaries.iter().any(|kept| kept.as_os_str() == name)); }
        Ok(removed)
    }
    fn verify_cached_binary(&self, release: &BinaryRelease) -> Result<()> {
        // Inode, ctime and size change on replacement or in-place rewrite even
        // when mtime is restored; only a successful digest is remembered.
        type Identity = noli_platform::fs::Stamp;
        static VERIFIED: std::sync::LazyLock<parking_lot::Mutex<std::collections::HashMap<PathBuf, (String, Identity)>>> = std::sync::LazyLock::new(Default::default);
        let path=self.binary_path(release);
        let metadata=std::fs::symlink_metadata(&path).map_err(|_| "Private executable is missing")?;
        if !metadata.is_file() { return Err("Private executable is not a regular file".into()); }
        let identity=noli_platform::fs::Stamp::with_metadata(&path,&metadata,false).map_err(|_| "Private executable is missing")?;
        if VERIFIED.lock().get(&path).is_some_and(|(digest, known)| *digest == release.sha256 && *known == identity) { return Ok(()); }
        VERIFIED.lock().remove(&path);
        if digest_file(&path)?!=release.sha256 { return Err("Private executable cache is corrupt; connect and retry preparation".into()); }
        // Refresh legacy Noli-owned shims on the first verified selection,
        // including offline startup; never modify the official executable.
        prepare_bun_command(&path, &path.parent().ok_or("Invalid private release path")?.join("bin"))?;
        VERIFIED.lock().insert(path,(release.sha256.clone(),identity));
        Ok(())
    }
}

/// Native PluginManager links the selected immutable bridge into each profile.
/// Never follow that link while examining mutable state; publication recreates
/// it from the independently verified candidate release.
fn selected_bridge_link(path: &Path) -> Result<bool> {
    let Some(root)=path.ancestors().find(|ancestor| ancestor.file_name().is_some_and(|name|name=="root") && ancestor.parent().and_then(Path::parent).and_then(Path::file_name).is_some_and(|name|name=="generations")) else { return Ok(false); };
    let relative=path.strip_prefix(root).map_err(|_| "Invalid bridge state path")?;
    let parts:Vec<_>=relative.components().collect();
    if parts.len()!=5 || parts[0].as_os_str()!="profiles" || parts[2].as_os_str()!="plugins" || parts[3].as_os_str()!="node_modules" || parts[4].as_os_str()!="omp-noli" { return Ok(false); }
    let profile=parts[1].as_os_str().to_str().ok_or("Invalid private profile path")?;
    if !native_profile_name(profile) { return Ok(false); }
    let data=root.parent().and_then(Path::parent).and_then(Path::parent).and_then(Path::parent).ok_or("Invalid private generation path")?;
    let managed=ManagedRuntime::with_tool_path(data,None);
    let selected=managed.selection()?;
    if managed.state_root(&selected)!=root { return Ok(false); }
    let expected=crate::bridge_updates::Active { version:selected.bridge_version,commit:selected.bridge_commit }.directory(data)?;
    let target=std::fs::read_link(path).map_err(|_| "Cannot inspect private bridge link")?;
    if target!=expected { return Ok(false); }
    let metadata=std::fs::symlink_metadata(&expected).map_err(|_| "Selected bridge release is missing")?;
    let releases=std::fs::symlink_metadata(expected.parent().ok_or("Invalid bridge release path")?).map_err(|_| "Selected bridge release parent is missing")?;
    if !metadata.is_dir() || !releases.is_dir() { return Ok(false); }
    Ok(true)
}

/// Package managers create relative bin/dependency links within a private
/// package store (see `package_store`). Validate their resolved target, but
/// retain the original relative spelling so the copied generation never
/// refers back to the old one.
/// Windows directory links are junctions, which hold only absolute paths:
/// their target is spelled relative to the link's folder instead.
fn package_link_target(path: &Path) -> Result<Option<PathBuf>> {
    let Some(root)=path.ancestors().find(|ancestor| ancestor.file_name().is_some_and(|name|name=="root") && ancestor.parent().and_then(Path::parent).and_then(Path::file_name).is_some_and(|name|name=="generations")) else { return Ok(None); };
    let relative=path.strip_prefix(root).map_err(|_| "Invalid private package path")?;
    let Some(store)=package_store(relative) else { return Ok(None); };
    let unsafe_link=|problem: &str| format!("Private package contains {problem}: {}", relative.display());
    let target=std::fs::read_link(path).map_err(|_| "Cannot inspect private package link")?;
    #[cfg(windows)]
    let target=match path.parent() {
        Some(folder) if target.is_absolute() => relative_from(folder, &target).ok_or_else(|| unsafe_link("a link to another drive"))?,
        _ => target,
    };
    if target.is_absolute() { return Err(unsafe_link("an absolute link")); }
    let package=std::fs::canonicalize(root.join(store)).map_err(|_| "Cannot resolve private package storage")?;
    let root=std::fs::canonicalize(root).map_err(|_| "Cannot resolve private generation storage")?;
    let resolved=std::fs::canonicalize(path).map_err(|_| unsafe_link("a broken link"))?;
    if !package.starts_with(root) || !resolved.starts_with(package) { return Err(unsafe_link("an escaping link")); }
    Ok(Some(target))
}

/// The package store holding a link, as a path from the state root: a
/// profile's plugin packages, or one environment OMP's JS eval tool installs
/// packages into (`agent/cache/eval-js/environments/<id>/node_modules`,
/// issue #360). The link must be inside the store, never the store itself.
fn package_store(relative: &Path) -> Option<PathBuf> {
    let parts: Vec<_> = relative.components().map(|part| part.as_os_str()).collect();
    let [profiles, profile, rest @ ..] = parts.as_slice() else { return None; };
    if *profiles != "profiles" || !profile.to_str().is_some_and(native_profile_name) { return None; }
    let store = match rest {
        [plugins, modules, _, ..] if *plugins == "plugins" && *modules == "node_modules" => 2,
        [agent, cache, eval, environments, _, modules, _, ..] if *agent == "agent" && *cache == "cache" && *eval == "eval-js"
            && *environments == "environments" && *modules == "node_modules" => 6,
        _ => return None,
    };
    Some(parts[..2 + store].iter().collect())
}

/// A path inside a generation as named from its state root, for errors that
/// must say which link to inspect; the full path outside a generation.
fn state_path(path: &Path) -> String {
    path.ancestors().find(|ancestor| ancestor.file_name().is_some_and(|name|name=="root") && ancestor.parent().and_then(Path::parent).and_then(Path::file_name).is_some_and(|name|name=="generations"))
        .and_then(|root| path.strip_prefix(root).ok()).unwrap_or(path).display().to_string()
}

/// Disposable runtime trees are scanned for owners without following links.
/// Bun's download cache is rebuilt, not copied across state generations.
fn disposable_state(path: &Path) -> bool {
    let Some(root) = path.ancestors().find(|ancestor| ancestor.file_name().is_some_and(|name| name == "root") && ancestor.parent().and_then(Path::parent).and_then(Path::file_name).is_some_and(|name| name == "generations")) else { return false; };
    let Ok(relative) = path.strip_prefix(root) else { return false; };
    if relative.starts_with("xdg") || relative.starts_with("python-gateway") || relative.starts_with("bun/cache") { return true; }
    let mut parts = relative.components();
    if parts.next().is_none_or(|part| part.as_os_str() != "profiles") { return false; }
    let Some(profile) = parts.next().and_then(|part| part.as_os_str().to_str()) else { return false; };
    native_profile_name(profile)
        && parts.next().is_some_and(|part| matches!(part.as_os_str().to_str(), Some("run" | "puppeteer")))
}

/// Chromium profile data is durable; only its process-singleton symlinks are
/// ephemeral. Never follow SingletonSocket outside the private generation.
fn browser_singleton(path: &Path) -> bool {
    let Some(root) = path.ancestors().find(|ancestor| ancestor.file_name().is_some_and(|name| name == "root") && ancestor.parent().and_then(Path::parent).and_then(Path::file_name).is_some_and(|name| name == "generations")) else { return false; };
    let Ok(relative) = path.strip_prefix(root) else { return false; };
    let mut parts = relative.components();
    if parts.next().is_none_or(|part| part.as_os_str() != "profiles") { return false; }
    let Some(profile) = parts.next().and_then(|part| part.as_os_str().to_str()) else { return false; };
    if !native_profile_name(profile) { return false; }
    parts.next().is_some_and(|part| part.as_os_str() == "browser-profiles")
        && parts.next().is_some()
        && parts.next().is_some_and(|part| matches!(part.as_os_str().to_str(), Some("SingletonLock" | "SingletonCookie" | "SingletonSocket")))
        && parts.next().is_none()
}

fn browser_owner_running(path: &Path) -> Result<bool> {
    let target = std::fs::read_link(path).map_err(|_| "Cannot inspect private browser owner")?;
    let pid = target.to_str().and_then(|text| text.rsplit_once('-'))
        .filter(|(host, _)| !host.is_empty())
        .and_then(|(_, pid)| pid.parse::<u32>().ok()).filter(|pid| *pid > 0)
        .ok_or("Cannot validate private browser owner; close the browser before activation")?;
    Ok(noli_platform::process::exists(pid))
}

/// Native brokers and tiny workers outlive the CLI and own mutable state.
/// Do not kill detached user work: activation stays pending until it stops.
pub(crate) async fn wait_shared_services(root: &Path, cancel: &CancellationToken) -> Result<()> {
    fn running(directory: &Path, depth: usize) -> Result<bool> {
        if depth > 128 { return Err("Private service state exceeds nesting limit".into()); }
        let entries = match std::fs::read_dir(directory) { Ok(entries) => entries, Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(false), Err(_) => return Err("Cannot inspect private service quiescence".into()) };
        for entry in entries {
            let entry = entry.map_err(|_| "Cannot inspect private native service")?;
            let metadata = std::fs::symlink_metadata(entry.path()).map_err(|_| "Cannot inspect private native service")?;
            if metadata.file_type().is_symlink() {
                if browser_singleton(&entry.path()) {
                    if entry.file_name() == "SingletonLock" && browser_owner_running(&entry.path())? { return Ok(true); }
                    continue;
                }
                if disposable_state(&entry.path()) || selected_bridge_link(&entry.path())? || package_link_target(&entry.path())?.is_some() { continue; }
                return Err(format!("Private service tree contains an unsafe link: {}", state_path(&entry.path())));
            }
            if metadata.is_dir() {
                if running(&entry.path(), depth+1)? { return Ok(true); }
            } else if entry.file_name().to_str().is_some_and(|name| name.ends_with(".pid")) && metadata.len() <= 4096 {
                let bytes = noli_platform::fs::read(entry.path()).map_err(|_| "Cannot inspect native service owner")?;
                let pid = serde_json::from_slice::<Value>(&bytes).ok().and_then(|value|value["pid"].as_i64())
                    .or_else(|| std::str::from_utf8(&bytes).ok().and_then(|text|text.trim().parse().ok()));
                if let Some(pid) = pid.and_then(|pid|u32::try_from(pid).ok()).filter(|pid| *pid>0)
                    && noli_platform::process::exists(pid) { return Ok(true); }
            } else {
                // Windows services listen on named pipes, never on files here.
                #[cfg(unix)]
                {
                    use std::os::unix::fs::FileTypeExt;
                    if metadata.file_type().is_socket() && std::os::unix::net::UnixStream::connect(entry.path()).is_ok() { return Ok(true); }
                }
            }
        }
        Ok(false)
    }
    loop {
        if !running(root,0)? { return Ok(()); }
        tokio::select! { ()=cancel.cancelled()=>return Err("Activation cancelled while native shared work remained active".into()), ()=tokio::time::sleep(Duration::from_secs(1))=>{} }
    }
}

/// Launch preparation writes the selected generation, so each preparation job
/// owns a share of the activation lease until it actually finishes, even when
/// its waiter is cancelled; an updater cannot copy the generation meanwhile.
/// A cancelled waiter never launches a child.
#[derive(Debug)]
struct PinnedLauncher { inner: ProfileLauncher, lease: Arc<OwnedRwLockReadGuard<()>> }
#[async_trait::async_trait]
impl Launcher for PinnedLauncher {
    async fn launch(&self, mut command: LaunchCommand) -> std::result::Result<Child, noli_protocol::AgentError> {
        let inner = self.inner.clone();
        let command = noli_adapter_omp::run_preparation(self.lease.clone(), move || {
            #[cfg(test)] write_gate(&inner.root.join("profiles").join(&inner.profile).join("agent"));
            inner.apply(&mut command).map(|()| command)
        }).await.map_err(|_| noli_protocol::AgentError::Agent { message: "Private runtime preparation was interrupted".into() })??;
        let child = self.inner.launcher.launch(command).await?;
        if let Some(pid) = child.id() { retain_process_lease(pid, self.lease.clone()); }
        Ok(child)
    }
}

#[derive(Debug)]
struct ManagedLauncher { managed: ManagedRuntime, id: String, base: Arc<dyn Launcher>, overlays: Vec<PathBuf>, sdk: bool }
#[async_trait::async_trait]
impl Launcher for ManagedLauncher {
    async fn launch(&self, mut command: LaunchCommand) -> std::result::Result<Child, noli_protocol::AgentError> {
        let lease = Arc::new(self.managed.activation.clone().read_owned().await);
        // Selection parsing, the first executable digest, profile directory
        // and launch preparation are filesystem work; keep them off executor workers.
        let (managed, id, base, overlays, sdk) = (self.managed.clone(), self.id.clone(), self.base.clone(), self.overlays.clone(), self.sdk);
        let command = noli_adapter_omp::run_preparation(lease.clone(), move || -> std::result::Result<LaunchCommand, noli_protocol::AgentError> {
            let failed = |message: String| noli_protocol::AgentError::Agent { message };
            managed.require_recovered().map_err(failed)?;
            let selected = managed.selection().map_err(failed)?;
            let root = managed.state_root(&selected);
            let profile = ManagedRuntime::paths_at(&root, &id);
            #[cfg(test)] write_gate(&profile.agent_dir);
            create_private_dir(&profile.agent_dir).map_err(|_| failed("Cannot prepare private profile".into()))?;
            crate::bundled_agents::ensure_bundled_agents(&profile.agent_dir).map_err(failed)?;
            let binary = managed.binary_path(&selected.binary);
            let sdk_root = binary.with_file_name("sdk/node_modules/@oh-my-pi/pi-coding-agent");
            managed.refresh_bundled_skills(&profile.agent_dir, &sdk_root);
            let sentinel = profile.agent_dir.join("noli-empty.yml");
            if !sentinel.exists() { write_atomic(&sentinel, b"{}\n", 0o600).map_err(|_| failed("Cannot prepare private overlay".into()))?; }
            let wrapper = ProfileLauncher { launcher: base, sdk_root, binary, root, profile: ManagedRuntime::native_profile(&id), config_files: overlays, tool_path: managed.tool_path.clone(), sdk };
            wrapper.apply(&mut command)?;
            Ok(command)
        }).await.map_err(|_| noli_protocol::AgentError::Agent { message: "Private runtime preparation was interrupted".into() })??;
        let child = self.base.launch(command).await?;
        if let Some(pid) = child.id() { retain_process_lease(pid, lease); }
        Ok(child)
    }
}
fn retain_process_lease(pid: u32, lease: Arc<OwnedRwLockReadGuard<()>>) {
    tokio::spawn(async move {
        let _lease = lease;
        loop {
            if !noli_platform::process::exists(pid) { return; }
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
    });
}
/// Recreates a validated relative package link inside the staged state: a
/// symbolic link on Unix, a junction on Windows (no privilege needed).
fn stage_link(relative: &Path, target: &Path) -> std::io::Result<()> {
    noli_platform::fs::link_dir(relative, target)
}

/// `target` spelled relative to the folder `base`; `None` when they share
/// no root (another drive on Windows).
#[cfg(windows)]
fn relative_from(base: &Path, target: &Path) -> Option<PathBuf> {
    let base: Vec<_> = base.components().collect();
    let target: Vec<_> = target.components().collect();
    let common = base.iter().zip(&target).take_while(|(a, b)| a == b).count();
    if common == 0 { return None; }
    let mut relative = PathBuf::new();
    for _ in common..base.len() { relative.push(".."); }
    for part in &target[common..] { relative.push(part); }
    Some(relative)
}

fn gib(bytes: u64) -> String { format!("{:.1} GiB", bytes as f64 / (1024.0 * 1024.0 * 1024.0)) }
/// Bytes `copy_state` would copy, refusing the same links and special files
/// without writing anything.
fn measure_state(source: &Path) -> Result<u64> {
    let mut bytes = 0;
    walk_state(source, None, &mut bytes, &mut 0, 0)?;
    Ok(bytes)
}
/// Removes each real directory directly under `parent` that `retained` does
/// not name; links and files are left alone. Best effort per tree.
fn remove_unretained(parent: &Path, retained: impl Fn(&std::ffi::OsStr) -> bool) -> usize {
    if !std::fs::symlink_metadata(parent).is_ok_and(|metadata| metadata.is_dir()) { return 0; }
    let Ok(entries) = std::fs::read_dir(parent) else { return 0; };
    let mut removed = 0;
    for entry in entries.flatten() {
        if retained(&entry.file_name()) || !entry.file_type().is_ok_and(|kind| kind.is_dir()) { continue; }
        if std::fs::remove_dir_all(entry.path()).is_ok() { removed += 1; }
    }
    removed
}
pub(crate) fn copy_state(source: &Path, target: &Path) -> Result<()> {
    walk_state(source, Some(target), &mut 0, &mut 0, 0)
}
/// Consistent copy runs under the activation writer; never copies live sockets,
/// process leases or pid state into a new generation. Without `target` it
/// only validates and counts.
fn walk_state(source: &Path, target: Option<&Path>, bytes: &mut u64, entries: &mut usize, depth: usize) -> Result<()> {
    let metadata = std::fs::symlink_metadata(source).map_err(|_| "Cannot read state backup source")?;
    if disposable_state(source) { return Ok(()); }
    if metadata.file_type().is_symlink() && browser_singleton(source) { return Ok(()); }
    if metadata.file_type().is_symlink() && selected_bridge_link(source)? { return Ok(()); }
    *entries += 1;
    if depth > 128 || *entries > 100_000 { return Err("State protection encountered excessive entries".into()); }
    *bytes = bytes.checked_add(metadata.len()).ok_or("State backup size overflow")?;
    if metadata.file_type().is_symlink() {
        let relative=package_link_target(source)?.ok_or_else(|| format!("State protection encountered an unsafe link: {}", state_path(source)))?;
        if let Some(target) = target { stage_link(&relative,target).map_err(|_| "Cannot stage private package link")?; }
    } else if metadata.is_dir() {
        if let Some(target) = target { create_private_dir(target).map_err(|_| "Cannot stage protected state")?; }
        for entry in std::fs::read_dir(source).map_err(|_| "Cannot enumerate private state")? {
            let entry = entry.map_err(|_| "Cannot enumerate private state")?;
            if matches!(entry.file_name().to_str(), Some("run" | "xdg" | "python-gateway")) { continue; }
            let child = target.map(|target| target.join(entry.file_name()));
            walk_state(&entry.path(), child.as_deref(), bytes, entries, depth+1)?;
        }
    } else if metadata.is_file() {
        let Some(target) = target else { return Ok(()) };
        let mut input = noli_platform::fs::open(source).map_err(|_| "Cannot read protected state")?;
        let mut output = noli_platform::fs::PrivateOpenOptions::new().write(true).create_new(true).open(target).map_err(|_| "Cannot write protected state")?;
        if std::io::copy(&mut input, &mut output).map_err(|_| "Cannot copy protected state")? != metadata.len() { return Err("State changed while protecting it; retry at quiescence".into()); }
        output.sync_all().map_err(|_| "Cannot persist protected state")?;
    } else { return Err("State backup contains active special files; stop shared native services before activation".into()); }
    Ok(())
}

/// How a native command ended, without anything it printed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum NativeExit {
    Code(i32),
    /// Ended by this Unix signal.
    Signal(i32),
    Unknown,
}
impl NativeExit {
    fn of(status: std::process::ExitStatus) -> Self {
        #[cfg(unix)]
        if let Some(signal) = std::os::unix::process::ExitStatusExt::signal(&status) { return Self::Signal(signal); }
        status.code().map_or(Self::Unknown, Self::Code)
    }
}

/// How a private native command failed to produce its output.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum NativeFailure {
    NotStarted,
    OutputMissing,
    OutputInterrupted,
    OutputTooLarge,
    CompletionUnavailable,
    Exited(NativeExit),
    TimedOut(Duration),
}

/// A native command as failure reports name it. Published: the program's
/// file name and the argument count. The whole command line, redacted as a
/// best effort, goes only to the server's private log.
#[derive(Debug, Clone)]
pub(crate) struct NativeCommand {
    program: String,
    arguments: usize,
    logged: String,
}
impl NativeCommand {
    pub(crate) fn new(program: &Path, args: &[String]) -> Self {
        let line = std::iter::once(program.display().to_string()).chain(args.iter().cloned()).collect::<Vec<_>>().join(" ");
        Self {
            program: program.file_name().map_or_else(|| "native command".into(), |name| name.to_string_lossy().into_owned()),
            arguments: args.len(),
            logged: bounded(redact_secrets(&line), LOGGED_COMMAND),
        }
    }
}

/// A private native command that produced no usable output. What it
/// printed and its arguments can carry credentials no redaction reliably
/// finds, so the error says only which program failed, how and when; its
/// diagnostic ID finds the details in the server's private log
/// (`<server dir>/logs/server.log`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct NativeCommandError {
    pub(crate) failure: NativeFailure,
    pub(crate) program: String,
    pub(crate) arguments: usize,
    pub(crate) elapsed: Duration,
    pub(crate) diagnostic: String,
}
impl NativeCommandError {
    /// Logs `command` and `detail` (stderr, or why it couldn't start) under a
    /// fresh diagnostic ID, which the error carries.
    fn new(failure: NativeFailure, command: &NativeCommand, elapsed: Duration, detail: &str) -> Self {
        let diagnostic = log_diagnostic("native command failed", Some(&command.logged), detail);
        Self { failure, program: command.program.clone(), arguments: command.arguments, elapsed, diagnostic }
    }
}
impl std::fmt::Display for NativeCommandError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self.failure {
            NativeFailure::NotStarted => f.write_str("Private OMP command could not start")?,
            NativeFailure::OutputMissing => f.write_str("Native command output missing")?,
            NativeFailure::OutputInterrupted => f.write_str("Native command output interrupted")?,
            NativeFailure::OutputTooLarge => f.write_str("Native command output exceeds limit")?,
            NativeFailure::CompletionUnavailable => f.write_str("Native command completion unavailable")?,
            NativeFailure::Exited(NativeExit::Code(code)) => write!(f, "Private native command failed with exit code {code}; previous working selection retained")?,
            NativeFailure::Exited(NativeExit::Signal(signal)) => write!(f, "Private native command ended by signal {signal}; previous working selection retained")?,
            NativeFailure::Exited(NativeExit::Unknown) => f.write_str("Private native command failed; previous working selection retained")?,
            NativeFailure::TimedOut(limit) => write!(f, "Private native command timed out (limit {limit:?})")?,
        }
        let plural = if self.arguments == 1 { "" } else { "s" };
        write!(f, " after {:.1}s: {} with {} argument{plural} (diagnostic {} in the server log)", self.elapsed.as_secs_f64(), self.program, self.arguments, self.diagnostic)
    }
}
impl From<NativeCommandError> for String {
    fn from(error: NativeCommandError) -> Self { error.to_string() }
}
impl From<NativeCommandError> for ReleaseError {
    fn from(error: NativeCommandError) -> Self { error.to_string().into() }
}

/// Writes `detail` (and `command`, when there is one) to the server's
/// private log under a fresh diagnostic ID and returns the ID. Both are
/// redacted as a best effort; the log is an owner-only file.
fn log_diagnostic(what: &str, command: Option<&str>, detail: &str) -> String {
    let diagnostic = uuid::Uuid::new_v4().simple().to_string()[..16].to_owned();
    let (command, detail) = (command.unwrap_or(""), redact_secrets(detail));
    #[cfg(test)]
    LOGGED_DIAGNOSTICS.lock().unwrap_or_else(std::sync::PoisonError::into_inner).push(format!("diagnostic={diagnostic} command={command} detail={detail}"));
    tracing::warn!(diagnostic = %diagnostic, command = %command, detail = %detail, "{what}");
    diagnostic
}
/// What [`log_diagnostic`] wrote, for tests: a per-thread `tracing` test
/// subscriber misses events while other test threads change dispatchers.
#[cfg(test)]
static LOGGED_DIAGNOSTICS: std::sync::Mutex<Vec<String>> = std::sync::Mutex::new(Vec::new());
#[cfg(test)]
fn logged_diagnostic(diagnostic: &str) -> Option<String> {
    LOGGED_DIAGNOSTICS.lock().unwrap_or_else(std::sync::PoisonError::into_inner).iter().find(|entry| entry.contains(diagnostic)).cloned()
}
/// `error` with a diagnostic ID for `stderr` in the server's private log,
/// when the command wrote any; never the text itself.
fn with_stderr(error: String, stderr: &str) -> String {
    if stderr.is_empty() { return error; }
    let diagnostic = log_diagnostic("native check failed", None, stderr);
    format!("{error} (diagnostic {diagnostic} in the server log)")
}

/// Bytes of redacted stderr a failure log entry keeps; older lines are dropped.
const STDERR_TAIL: usize = 2048;
/// A stderr line longer than this is omitted, not redacted: its start, which
/// may name the credential in it, would be gone by the time it ends.
const STDERR_LINE: usize = 16 * 1024;
/// Bytes of a redacted command line a failure log entry keeps.
const LOGGED_COMMAND: usize = 4096;

/// `text` cut to at most `limit` bytes, at a character boundary, marked `…`.
fn bounded(mut text: String, limit: usize) -> String {
    if text.len() > limit {
        text.truncate(text.floor_char_boundary(limit));
        text.push('…');
    }
    text
}

/// Masks credentials a command line or diagnostic may carry: URL user info,
/// the value after a secret-named flag, key or auth scheme (quoted values
/// whole, JSON `"name": value` pairs included), and well-known token
/// prefixes. Best effort, for the server's private log only: published
/// errors never carry this text. Lines are joined with ` | `.
pub(crate) fn redact_secrets(text: &str) -> String {
    let mut redactor = Redactor::default();
    text.lines().filter_map(|line| redactor.line(line)).collect::<Vec<_>>().join(" | ")
}

fn secret_name(word: &str) -> bool {
    const NAMES: [&str; 7] = ["token", "secret", "password", "passwd", "apikey", "api_key", "authorization"];
    let word = word.to_ascii_lowercase().replace('-', "_");
    NAMES.iter().any(|name| word.contains(name))
}
fn auth_scheme(word: &str) -> bool { matches!(word.to_ascii_lowercase().as_str(), "bearer" | "basic") }
/// The byte offset of the first unescaped `quote` in `text`.
fn closing_quote(text: &str, quote: char) -> Option<usize> {
    let mut escaped = false;
    for (index, character) in text.char_indices() {
        if escaped { escaped = false; } else if character == '\\' { escaped = true; } else if character == quote { return Some(index); }
    }
    None
}
/// The quote `value` opens and doesn't close within itself, if any.
fn opens_quote(value: &str) -> Option<char> {
    let value = value.trim_end_matches([',', ';']);
    let quote = value.chars().next().filter(|quote| matches!(quote, '"' | '\''))?;
    match closing_quote(&value[1..], quote) { Some(_) => None, None => Some(quote) }
}
/// `line` with the value of every `"name": value` (or `"name" = value`)
/// pair whose name is secret masked in place, quoted or not. An
/// unterminated quoted value is masked to the end of the line.
fn mask_quoted_pairs(line: &str) -> String {
    let mut out = String::with_capacity(line.len());
    let mut rest = line;
    while let Some(open) = rest.find('"') {
        let Some(close) = closing_quote(&rest[open + 1..], '"') else { break };
        let key = &rest[open + 1..open + 1 + close];
        out.push_str(&rest[..open + close + 2]);
        rest = &rest[open + close + 2..];
        let Some(value) = rest.trim_start().strip_prefix([':', '=']).filter(|_| secret_name(key)) else { continue };
        let value = value.trim_start();
        out.push_str(&rest[..rest.len() - value.len()]);
        if let Some(quote) = value.chars().next().filter(|quote| matches!(quote, '"' | '\'')) {
            out.push(quote);
            out.push_str("[redacted]");
            match closing_quote(&value[1..], quote) {
                Some(end) => { out.push(quote); rest = &value[end + 2..]; }
                None => rest = "",
            }
        } else {
            let end = value.find(|character: char| matches!(character, ',' | '}' | ']') || character.is_whitespace()).unwrap_or(value.len());
            out.push_str("[redacted]");
            rest = &value[end..];
        }
    }
    out.push_str(rest);
    out
}

/// [`redact_secrets`] one line at a time. Words are split on any whitespace,
/// and a pending mask lasts until a value takes it, across lines too.
#[derive(Default)]
struct Redactor {
    /// The next value is a secret: it follows a secret-named label
    /// (`password:`, `token=`), flag (`--api-key`) or `name =`, or an auth
    /// scheme.
    pending: bool,
    /// The previous word was a bare secret name, so a lone `=` or `:` marks it.
    named: bool,
    /// Inside a masked quoted value, until this quote closes it.
    quote: Option<char>,
}
impl Redactor {
    /// `line` redacted, or `None` when it has no words.
    fn line(&mut self, line: &str) -> Option<String> {
        const PREFIXES: [&str; 9] = ["sk-", "ghp_", "gho_", "ghs_", "github_pat_", "glpat-", "xoxb-", "xoxp-", "AIza"];
        let line = mask_quoted_pairs(line);
        let mut words = Vec::new();
        for word in line.split_whitespace() {
            if let Some(quote) = self.quote {
                // The rest of a masked quoted value: already shown as one mask.
                if closing_quote(word, quote).is_some() { self.quote = None; }
                continue;
            }
            let bare = word.trim_matches(['\'', '"', ',', ';']);
            if bare.is_empty() { words.push(word.to_owned()); continue; }
            if std::mem::take(&mut self.named) && matches!(bare, "=" | ":") {
                self.pending = true;
                words.push(word.to_owned());
                continue;
            }
            if std::mem::take(&mut self.pending) {
                self.pending = auth_scheme(bare);
                self.quote = opens_quote(word);
                words.push("[redacted]".to_owned());
                continue;
            }
            let masked = if let Some((key, _)) = bare.split_once(['=', ':']).filter(|(key, value)| secret_name(key) && !value.is_empty() && !value.starts_with("//")) {
                let value = word.split_once(['=', ':']).map_or("", |(_, value)| value);
                self.quote = opens_quote(value);
                format!("{key}=[redacted]")
            } else if PREFIXES.iter().any(|prefix| bare.starts_with(prefix) && bare.len() > prefix.len() + 8) {
                "[redacted]".to_owned()
            } else if let Some((scheme, rest)) = bare.split_once("://") && let Some((_, host)) = rest.split_once('/').map_or(rest, |(authority, _)| authority).rsplit_once('@') {
                let path = rest.split_once('/').map_or(String::new(), |(_, path)| format!("/{path}"));
                format!("{scheme}://{host}{path}")
            } else {
                word.to_owned()
            };
            // A label or flag without an inline value precedes the secret.
            let label = bare.strip_suffix([':', '=']).filter(|key| !key.contains([':', '=']))
                .or_else(|| bare.starts_with('-').then_some(bare).filter(|flag| !flag.contains(['=', ':'])));
            self.pending = label.is_some_and(secret_name) || auth_scheme(bare);
            self.named = !bare.contains([':', '=']) && secret_name(bare);
            words.push(masked);
        }
        (!words.is_empty()).then(|| words.join(" "))
    }
}

/// The redacted end of a stream of diagnostic lines. Each line is redacted
/// whole as it completes, so a credential never loses the label before it to
/// the byte bound; whole redacted lines are then dropped from the front.
#[derive(Default)]
struct RedactedTail {
    redactor: Redactor,
    lines: std::collections::VecDeque<String>,
    /// Bytes of `lines` with their ` | ` separators.
    kept: usize,
    partial: Vec<u8>,
    /// Inside an over-long line, which is dropped up to its end.
    skipping: bool,
}
impl RedactedTail {
    fn push(&mut self, mut bytes: &[u8]) {
        while let Some(end) = bytes.iter().position(|byte| *byte == b'\n') {
            self.extend(&bytes[..end]);
            if !std::mem::take(&mut self.skipping) { self.complete(); }
            bytes = &bytes[end + 1..];
        }
        self.extend(bytes);
    }
    fn extend(&mut self, bytes: &[u8]) {
        if self.skipping { return; }
        self.partial.extend_from_slice(bytes);
        if self.partial.len() > STDERR_LINE {
            self.partial = Vec::new();
            self.skipping = true;
            // The omitted start may have named a secret: mask the next value.
            self.redactor.pending = true;
            self.keep(format!("[a line over {STDERR_LINE} bytes omitted]"));
        }
    }
    fn complete(&mut self) {
        let line = std::mem::take(&mut self.partial);
        if let Some(line) = self.redactor.line(&String::from_utf8_lossy(&line)) { self.keep(line); }
    }
    fn keep(&mut self, line: String) {
        self.kept += line.len() + 3;
        self.lines.push_back(line);
        while self.kept > STDERR_TAIL && self.lines.len() > 1 {
            self.kept -= self.lines.pop_front().map_or(0, |line| line.len() + 3);
        }
    }
    /// The kept lines and a last unterminated one, joined with ` | `. A last
    /// line alone over the bound keeps its end: it was redacted whole.
    fn finish(mut self) -> String {
        if !self.skipping && !self.partial.is_empty() { self.complete(); }
        let text = Vec::from(self.lines).join(" | ");
        match text.len().checked_sub(STDERR_TAIL) {
            Some(excess) if excess > 0 => {
                let start = (excess..=text.len()).find(|index| text.is_char_boundary(*index)).unwrap_or(text.len());
                format!("…{}", &text[start..])
            }
            _ => text,
        }
    }
}

pub(crate) async fn output(launcher: &Arc<dyn Launcher>, cwd: &Path, args: Vec<String>, limit: Duration, cap: usize) -> Result<Vec<u8>, NativeCommandError> {
    let command = NativeCommand::new(Path::new(OMP_EXECUTABLE), &args);
    let started = std::time::Instant::now();
    let child = launcher.launch(LaunchCommand { binary: None, args, working_dir: cwd.into(), env: vec![], env_remove: vec![] }).await
        .map_err(|error| NativeCommandError::new(NativeFailure::NotStarted, &command, started.elapsed(), &error.to_string()))?;
    child_output(child, command, limit, cap).await
}
/// The end of a native command's stderr, kept only for the failure's entry
/// in the server's private log: a setup step that fails or hangs can't be
/// identified otherwise. Redacted line by line as it arrives ([`RedactedTail`]).
struct StderrTail {
    tail: Arc<parking_lot::Mutex<RedactedTail>>,
    drain: tokio::task::JoinHandle<()>,
}
impl StderrTail {
    fn capture(stderr: Option<tokio::process::ChildStderr>) -> Self {
        let tail = Arc::new(parking_lot::Mutex::new(RedactedTail::default()));
        let drain = tokio::spawn({ let tail = tail.clone(); async move {
            let Some(mut stderr) = stderr else { return };
            let mut buffer = [0; 4096];
            while let Ok(count) = stderr.read(&mut buffer).await {
                if count == 0 { break; }
                tail.lock().push(&buffer[..count]);
            }
        }});
        Self { tail, drain }
    }
    fn discard(self) { self.drain.abort(); }
    /// The redacted tail, once the child has been killed. The last lines
    /// usually arrive as it dies; a grandchild holding the pipe open must not
    /// hold up the report.
    async fn finish(mut self) -> String {
        if tokio::time::timeout(Duration::from_millis(500), &mut self.drain).await.is_err() { self.drain.abort(); }
        std::mem::take(&mut *self.tail.lock()).finish()
    }
}

/// Runs `child` (described by `command`) to completion and returns its stdout.
/// These commands run without credentials in their environment.
async fn child_output(mut child: Child, command: NativeCommand, limit: Duration, cap: usize) -> Result<Vec<u8>, NativeCommandError> {
    let started = std::time::Instant::now();
    // These commands have no request body. Closing the owned pipe is required:
    // shutdown alone leaves ChildStdin open and embedded Bun can await its EOF.
    drop(child.stdin.take());
    let stderr = StderrTail::capture(child.stderr.take());
    let result = match child.stdout.take() {
        None => Err(NativeFailure::OutputMissing),
        Some(mut stdout) => tokio::time::timeout(limit, async {
            let mut bytes = Vec::new(); let mut buffer = [0;8192];
            loop { let count = stdout.read(&mut buffer).await.map_err(|_| NativeFailure::OutputInterrupted)?; if count == 0 { break; }
                if count > cap.saturating_sub(bytes.len()) { return Err(NativeFailure::OutputTooLarge); }
                bytes.extend_from_slice(&buffer[..count]); }
            let status = child.wait().await.map_err(|_| NativeFailure::CompletionUnavailable)?;
            if !status.success() { return Err(NativeFailure::Exited(NativeExit::of(status))); }
            Ok(bytes)
        }).await.unwrap_or(Err(NativeFailure::TimedOut(limit))),
    };
    let failure = match result { Ok(bytes) => { stderr.discard(); return Ok(bytes); }, Err(failure) => failure };
    let elapsed = started.elapsed();
    let _ = child.kill().await;
    Err(NativeCommandError::new(failure, &command, elapsed, &stderr.finish().await))
}

/// Credential-free native protocol and authenticated bridge proof before pair publication.
pub(crate) async fn readiness(launcher: &Arc<dyn Launcher>, cwd: &Path, bridge_dir: &Path, expected_session: Option<&str>) -> Result<()> {
    // A short Unix socket path (see noli_adapter_omp::Bridge::create).
    let parent = if cfg!(unix) { PathBuf::from("/tmp") } else { std::env::temp_dir() };
    let socket_dir = tempfile::Builder::new().prefix("noli-").tempdir_in(parent).map_err(|_| "Cannot create bridge proof directory")?;
    noli_platform::fs::set_private(socket_dir.path())
        .map_err(|_| "Cannot secure bridge proof directory")?;
    let token = uuid::Uuid::new_v4().to_string();
    let token_file = socket_dir.path().join("bridge-bootstrap.token");
    write_atomic(&token_file, token.as_bytes(), 0o600)
        .map_err(|_| "Cannot prepare private bridge bootstrap")?;
    let setup = socket_dir.path().join("noli-setup.ts");
    write_atomic(
        &setup,
        noli_adapter_omp::READINESS_EXTENSION.as_bytes(),
        0o600,
    )
    .map_err(|_| "Cannot prepare model-free readiness probe")?;
    let mut child = launcher
        .launch(LaunchCommand {
            binary: None,
            args: vec![
                "--mode".into(),
                "rpc-ui".into(),
                "--no-session".into(),
                "--no-title".into(),
                "--no-prewalk".into(),
                "--no-pty".into(),
                "--no-skills".into(),
                "--no-rules".into(),
                "--no-lsp".into(),
                "--extension".into(),
                bridge_dir.to_string_lossy().into(),
                "--extension".into(),
                setup.to_string_lossy().into(),
                "--model".into(),
                "noli-setup/readiness".into(),
            ],
            working_dir: cwd.into(),
            env: vec![
                (
                    "NOLI_BRIDGE_DIR".into(),
                    socket_dir.path().to_string_lossy().into(),
                ),
                (
                    "NOLI_BRIDGE_TOKEN_FILE".into(),
                    token_file.to_string_lossy().into(),
                ),
            ],
            env_remove: vec!["NOLI_BRIDGE_TOKEN".into()],
        })
        .await
        .map_err(|_| "Candidate native RPC could not start")?;
    let pid = child.id().ok_or("Candidate RPC process missing")?;
    let stdout = child.stdout.take().ok_or("Candidate RPC output missing")?;
    let stderr = StderrTail::capture(child.stderr.take());
    let mut reader = BufReader::new(stdout); let mut input = child.stdin.take().ok_or("Candidate RPC input missing")?;
    let result = tokio::time::timeout(Duration::from_secs(60), async {
        let ready = frame(&mut reader).await?;
        if ready["type"] != "ready" || !ready["supportedProtocolVersions"].as_array().is_some_and(|versions| versions.iter().any(|version| version == 2)) { return Err("Candidate OMP lacks native RPC protocol 2".into()); }
        for request in [json!({"id":"proof-1","type":"negotiate_protocol","protocolVersion":2}),json!({"id":"proof-2","type":"get_state"})] {
            input.write_all(format!("{request}\n").as_bytes()).await.map_err(|_| "Native proof write failed")?;
            loop { let value = frame(&mut reader).await?; if value["id"] == request["id"] {
                if value["success"] != true { return Err("Candidate native RPC readiness refused".into()); }
                if request["type"] == "get_state" {
                    let session = value["data"]["sessionId"].as_str().ok_or("Candidate native session identity missing")?;
                    if expected_session.is_some_and(|expected| expected != session) { return Err("Migrated native session identity changed".into()); }
                    let socket = noli_platform::ipc::Endpoint::new(socket_dir.path().join(format!("omp-{pid}.sock")));
                    let stream = loop { match noli_platform::ipc::connect(&socket).await { Ok(stream) => break stream, Err(_) => tokio::time::sleep(Duration::from_millis(50)).await } };
                    let (socket_input, mut socket_output) = noli_platform::ipc::split(stream); let mut socket_reader = BufReader::new(socket_input);
                    socket_output.write_all(format!("{}\n",json!({"id":0,"method":"hello","params":{"token":token}})).as_bytes()).await.map_err(|_| "Bridge proof unavailable")?;
                    let hello = frame(&mut socket_reader).await?;
                    if hello["result"]["protocol"] != 1 || hello["result"]["pid"] != pid || hello["result"]["sessionId"] != session { return Err("Candidate bridge does not own native session or protocol 1".into()); }
                    socket_output.write_all(format!("{}\n", json!({"id":1,"method":"capabilities.get","sessionId":session,"params":{}})).as_bytes()).await.map_err(|_| "Bridge capabilities proof unavailable")?;
                    loop { let caps = frame(&mut socket_reader).await?; if caps["id"] == 1 {
                        if caps["ok"] != true { return Err("Candidate bridge refused session-bound capability proof".into()); }
                        if !caps["result"]["capabilities"]["agents.output"]["available"].as_bool().unwrap_or(false) { return Err("Candidate bridge lacks required child transcript control".into()); }
                        // The proof launch configures no gateway catalog, so the bridge reports
                        // registration `not_ready` here; it only has to declare the capability.
                        if !caps["result"]["capabilities"]["gateway.request.register"].is_object() { return Err("Candidate bridge lacks required request registration".into()); }
                        break;
                    } }
                }
                break;
            } }
        }
        Ok(())
    }).await.unwrap_or_else(|_| Err("Candidate native/bridge readiness timed out".into()));
    let _ = child.kill().await; let _ = child.wait().await;
    match result { Ok(()) => { stderr.discard(); Ok(()) }, Err(error) => Err(with_stderr(error, &stderr.finish().await)) }
}
async fn frame<R: tokio::io::AsyncBufRead + Unpin>(reader: &mut R) -> Result<Value> {
    let mut bytes = Vec::new();
    loop { let available = reader.fill_buf().await.map_err(|_| "Native readiness stream interrupted")?;
        if available.is_empty() { return Err("Native readiness stream ended".into()); }
        let end = available.iter().position(|byte| *byte == b'\n'); let count = end.map_or(available.len(), |end| end+1);
        if bytes.len()+count > 1024*1024 { return Err("Native readiness frame too large".into()); }
        bytes.extend_from_slice(&available[..count]); reader.consume(count); if end.is_some() { break; }
    }
    serde_json::from_slice(&bytes).map_err(|_| "Native readiness returned invalid frame".into())
}

/// Validate an existing session through real native RPC before generation activation.
pub(crate) async fn validate_resume(launcher: &Arc<dyn Launcher>, cwd: &Path, handle: &Value) -> Result<()> {
    let file = handle["sessionFile"].as_str().ok_or("Persisted native handle has no session file")?;
    let expected = handle["sessionId"].as_str().ok_or("Persisted native handle has no session identity")?;
    let probe = tempfile::Builder::new().prefix("noli-resume-proof-").tempdir().map_err(|_| "Cannot create resume proof directory")?;
    let setup = probe.path().join("noli-setup.ts");
    write_atomic(&setup, noli_adapter_omp::READINESS_EXTENSION.as_bytes(), 0o600).map_err(|_| "Cannot prepare model-free resume probe")?;
    let mut child = launcher.launch(LaunchCommand { binary: None, args: vec!["--mode".into(), "rpc-ui".into(), "--resume".into(), file.into(), "--no-extensions".into(), "--no-title".into(), "--no-prewalk".into(), "--no-pty".into(), "--no-skills".into(), "--no-rules".into(), "--no-lsp".into(), "--extension".into(), setup.to_string_lossy().into(), "--model".into(), "noli-setup/readiness".into()], working_dir: cwd.into(), env: vec![], env_remove: vec![] }).await.map_err(|_| "Persisted native session cannot start")?;
    let stdout = child.stdout.take().ok_or("Native resume output missing")?;
    let mut reader = BufReader::new(stdout); let mut input = child.stdin.take().ok_or("Native resume input missing")?;
    let stderr = StderrTail::capture(child.stderr.take());
    let result = tokio::time::timeout(Duration::from_secs(60), async {
        let ready = frame(&mut reader).await?;
        if ready["type"] != "ready" { return Err("Persisted session native RPC did not become ready".into()); }
        for request in [json!({"id":"resume-1","type":"negotiate_protocol","protocolVersion":2}), json!({"id":"resume-2","type":"get_state"})] {
            input.write_all(format!("{request}\n").as_bytes()).await.map_err(|_| "Persisted session readiness write failed")?;
            loop { let response=frame(&mut reader).await?;if response["id"]==request["id"] {
                if response["success"]!=true { return Err("Native OMP refused the persisted session".into()); }
                if request["type"]=="get_state" && response["data"]["sessionId"]!=expected { return Err("Persisted native session identity changed; activation refused".into()); }
                break;
            } }
        }
        Ok(())
    }).await.unwrap_or_else(|_| Err("Persisted native session validation timed out".into()));
    let _=child.kill().await;let _=child.wait().await;
    match result { Ok(()) => { stderr.discard(); Ok(()) }, Err(error) => Err(with_stderr(error, &stderr.finish().await)) }
}

fn bounded_read(path: &Path) -> Result<Vec<u8>> {
    let metadata = std::fs::symlink_metadata(path).map_err(|_| "Native state is missing or unreadable")?;
    if !metadata.is_file() || metadata.len() > NATIVE_FILE_LIMIT { return Err("Native state is unsafe or exceeds the native file limit".into()); }
    let bytes = noli_platform::fs::read(path).map_err(|_| "Cannot read native state")?;
    if bytes.len() as u64 != metadata.len() { return Err("Native state changed while preparing the generation".into()); }
    Ok(bytes)
}
/// Migrate JSONL entries incrementally: session logs may grow beyond the
/// bounded size used for small native indexes, while each record stays bounded.
fn rewrite_jsonl(path: &Path, old: &Path, new: &Path) -> Result<()> {
    rewrite_jsonl_bounded(path, old, new, SESSION_LOG_LIMIT, NATIVE_FILE_LIMIT)
}
fn rewrite_jsonl_bounded(path: &Path, old: &Path, new: &Path, file_limit: u64, line_limit: u64) -> Result<()> {
    let metadata = std::fs::symlink_metadata(path).map_err(|_| "Native state is missing or unreadable")?;
    if !metadata.is_file() || metadata.len() > file_limit { return Err("Native state is unsafe or exceeds the native file limit".into()); }
    let temp = path.with_extension(format!("tmp-{}", uuid::Uuid::now_v7().simple()));
    let result = (|| {
        let input = noli_platform::fs::open(path).map_err(|_| "Cannot read native state")?;
        let mut reader = StdBufReader::new(input);
        let output = noli_platform::fs::PrivateOpenOptions::new().write(true).create_new(true).open(&temp).map_err(|_| "Cannot prepare migrated native state")?;
        let mut writer = std::io::BufWriter::new(output);
        let mut line = Vec::new();
        let mut changed = false;
        let mut read_bytes = 0_u64;
        loop {
            line.clear();
            let mut line_bytes = 0_u64;
            loop {
                let available = reader.fill_buf().map_err(|_| "Cannot read native state")?;
                if available.is_empty() { break; }
                let count = available.iter().position(|byte| *byte == b'\n').map_or(available.len(), |end| end + 1);
                line_bytes = line_bytes.checked_add(count as u64).ok_or("Native state record exceeds migration limit")?;
                if line_bytes > line_limit { return Err("Native state record exceeds migration limit".into()); }
                let ended = available[count - 1] == b'\n';
                line.extend_from_slice(&available[..count]);
                reader.consume(count);
                if ended { break; }
            }
            if line.is_empty() { break; }
            read_bytes = read_bytes.checked_add(line_bytes).ok_or("Native state exceeds migration limit")?;
            let newline = line.last() == Some(&b'\n');
            let end = line.len() - usize::from(newline);
            if end != 0 {
                let json_end = if line.get(end - 1) == Some(&b'\r') { end - 1 } else { end };
                let mut value: Value = serde_json::from_slice(&line[..json_end]).map_err(|_| format!("Corrupt native session entry; refusing partial migration: {}", state_path(path)))?;
                if rewrite_value(&mut value, old, new, None) {
                    changed = true;
                    serde_json::to_writer(&mut writer, &value).map_err(|_| "Cannot encode migrated native entry")?;
                    if newline { writer.write_all(b"\n").map_err(|_| "Cannot persist migrated native references")?; }
                } else {
                    writer.write_all(&line).map_err(|_| "Cannot persist migrated native references")?;
                }
            }
        }
        if read_bytes != metadata.len() { return Err("Native state changed while preparing the generation".into()); }
        if changed {
            writer.flush().map_err(|_| "Cannot persist migrated native references")?;
            writer.get_ref().sync_all().map_err(|_| "Cannot persist migrated native references")?;
            std::fs::rename(&temp, path).map_err(|_| "Cannot persist migrated native references")?;
        } else {
            drop(writer);
            std::fs::remove_file(&temp).map_err(|_| "Cannot clean temporary native migration")?;
        }
        Ok(())
    })();
    if result.is_err() { let _ = std::fs::remove_file(&temp); }
    result
}
/// An OMP session's `local/` folder: files agents write through `local://`,
/// not native state, so their content is never parsed or rewritten.
fn session_artifacts(directory: &Path) -> bool {
    directory.file_name().is_some_and(|name| name == "local")
        && directory.ancestors().nth(3).and_then(Path::file_name).is_some_and(|name| name == "sessions")
}
/// Rewrite only native structural path fields, never prompt/tool/message text.
/// Entries and native IDs stay byte-semantically intact; all branches retained.
pub(crate) fn rewrite_owned_references(tree:&Path,old:&Path,new:&Path)->Result<()> {
    fn visit(directory:&Path,old:&Path,new:&Path,depth:usize)->Result<()> {
        if depth>128 { return Err("Native state nesting exceeds migration limit".into()); }
        for entry in std::fs::read_dir(directory).map_err(|_|"Cannot enumerate native reference migration")? {
            let entry=entry.map_err(|_|"Cannot enumerate native references")?;let path=entry.path();let metadata=std::fs::symlink_metadata(&path).map_err(|_|"Cannot inspect native references")?;
            if metadata.file_type().is_symlink() { return Err("Native reference migration refuses symbolic links".into()); }
            if metadata.is_dir() { if !session_artifacts(&path) { visit(&path,old,new,depth+1)?; } }
            else if path.extension().is_some_and(|ext| ext == "jsonl") {
                rewrite_jsonl(&path, old, new)?;
            } else if matches!(path.file_name().and_then(|name|name.to_str()),Some("registry.json"|"session-index.json"|"sessions.json"|"agent-registry.json")) {
                let bytes=bounded_read(&path)?;
                let mut value:Value=serde_json::from_slice(&bytes).map_err(|_|format!("Corrupt native state JSON; refusing partial migration: {}",state_path(&path)))?;
                if rewrite_value(&mut value,old,new,None) {
                    let output=serde_json::to_vec(&value).map_err(|_|"Cannot encode migrated native state")?;
                    write_atomic(&path,&output,0o600).map_err(|_|"Cannot persist migrated native references")?;
                }
            }
        }Ok(())
    }
    visit(tree,old,new,0)
}
fn rewrite_value(value:&mut Value,old:&Path,new:&Path,key:Option<&str>)->bool {
    const PATHS:&[&str]=&["sessionFile","sessionPath","parentSession","previousSessionFiles","artifactDir","transcriptPath","statePath","blobPath"];
    match value {
        Value::String(text) if key.is_some_and(|key|PATHS.contains(&key)) => {
            if let Ok(relative)=Path::new(text).strip_prefix(old) { *text=new.join(relative).to_string_lossy().into_owned();true } else { false }
        },
        Value::Array(items) => {
            let mut changed = false;
            for item in items { changed |= rewrite_value(item, old, new, key); }
            changed
        },
        Value::Object(items) => {
            let mut changed = false;
            for (key, item) in items { changed |= rewrite_value(item, old, new, Some(key)); }
            changed
        },
        _=>false,
    }
}
/// Bounds and checks the installed SDK tree. `settled` is false while the installer
/// still runs: an entry it removed or renamed after being listed is then skipped
/// rather than failing preparation, since the strict settled walk follows.
pub(crate) fn validate_sdk_tree(root: &Path, path: &Path, bytes: &mut u64, entries: &mut usize, files: &mut std::collections::HashSet<noli_platform::fs::FileId>, depth: usize, settled: bool) -> Result<()> {
    let vanished = |error: &std::io::Error| !settled && error.kind() == std::io::ErrorKind::NotFound;
    let metadata=match std::fs::symlink_metadata(path) { Ok(metadata)=>metadata, Err(error) if vanished(&error)=>return Ok(()), Err(_)=>return Err("Cannot inspect official SDK stage".into()) };
    *entries+=1;
    if depth>128 || *entries>100_000 { return Err("Official SDK stage exceeds entry limit".into()); }
    if metadata.file_type().is_symlink() {
        let target=match std::fs::canonicalize(path) { Ok(target)=>target, Err(error) if vanished(&error)=>return Ok(()), Err(_)=>return Err("Official SDK stage contains broken link".into()) };
        let root=std::fs::canonicalize(root).map_err(|_| "Cannot resolve SDK storage")?;
        if !target.starts_with(root) { return Err("Official SDK stage contains an escaping link".into()); }
    } else if metadata.is_dir() {
        let listing=match std::fs::read_dir(path) { Ok(listing)=>listing, Err(error) if vanished(&error)=>return Ok(()), Err(_)=>return Err("Cannot enumerate official SDK stage".into()) };
        for entry in listing { validate_sdk_tree(root,&entry.map_err(|_| "Cannot enumerate SDK entry")?.path(),bytes,entries,files,depth+1,settled)?; }
    } else if metadata.is_file() {
        let id=match noli_platform::fs::FileId::with_metadata(path,&metadata,false) { Ok(id)=>id, Err(error) if vanished(&error)=>return Ok(()), Err(_)=>return Err("Cannot inspect official SDK stage".into()) };
        if files.insert(id) {
            *bytes=bytes.checked_add(metadata.len()).ok_or("SDK stage size overflow")?;
            if *bytes>2*1024*1024*1024 { return Err("Official SDK stage exceeds storage limit".into()); }
        }
    } else { return Err("Official SDK stage contains a special file".into()); }
    Ok(())
}

/// Writes a private executable fixture. Unix: a child owns the write handle,
/// so concurrent test forks can't inherit it (Linux refuses to run a file
/// with a writer open). Windows children inherit only handles marked
/// inheritable, which std's files never are, so it is written directly.
#[cfg(test)]
pub(crate) fn fixture_script(path: &Path, bytes: &[u8]) {
    #[cfg(unix)]
    {
        let mut writer = std::process::Command::new("sh")
            .args(["-c", "cat > \"$1\" && chmod 700 \"$1\"", "sh"])
            .arg(path)
            .stdin(Stdio::piped())
            .spawn()
            .expect("spawn script writer");
        writer.stdin.as_mut().expect("writer stdin").write_all(bytes).expect("write script");
        drop(writer.stdin.take());
        assert!(writer.wait().expect("script writer").success(), "script writer failed");
    }
    #[cfg(windows)]
    {
        let mut file = noli_platform::fs::PrivateOpenOptions::new().write(true).create(true).truncate(true).executable(true)
            .open(path).expect("create fixture executable");
        file.write_all(bytes).expect("write fixture executable");
    }
}

/// Unit factories use scripted subprocesses, but still pass the private-selection boundary.
#[cfg(test)]
pub(crate) fn seed_fixture(data: &Path) {
    let managed = ManagedRuntime::new(data);
    if managed.directory.join("active.json").exists() { return; }
    let bytes = b"#!/bin/sh\nexit 1\n";
    let binary = BinaryRelease { version: "18.6.1".into(), asset: platform_asset().unwrap(), sha256: hex(&Sha256::digest(bytes)) };
    let path = managed.binary_path(&binary);
    create_private_dir(path.parent().unwrap()).unwrap();
    fixture_script(&path, bytes);
    // Scripted launchers replace the process, not the private SDK admission check.
    let sdk = path.with_file_name("sdk/node_modules/@oh-my-pi/pi-coding-agent/src");
    create_private_dir(&sdk).unwrap();
    write_atomic(&sdk.join("cli.ts"), b"export {};\n", 0o600).unwrap();
    let selection = Selection {
        format: 1,
        id: "unit-fixture".into(),
        binary,
        bridge_version: crate::bridge_updates::FIXTURE_VERSION.into(),
        bridge_commit: "a".repeat(40),
        state_generation: "unit-fixture".into(),
        previous: None,
    };
    create_private_dir(&managed.state_root(&selection)).unwrap();
    managed.publish(&selection).unwrap();
}
#[cfg(test)]
impl ManagedRuntime {
    /// Pins OMP `version` with this platform's executable digest `sha256`,
    /// as a build qualified with that release would; other pins are kept.
    pub(crate) fn pin_release(&self, version: &str, sha256: &str) {
        use std::borrow::Cow;
        let assets = vec![(Cow::Owned(platform_asset().unwrap()), Cow::Owned(sha256.to_owned()))];
        self.releases.pin(crate::release_http::Pins { omp_version: Cow::Owned(version.to_owned()), omp_assets: Cow::Owned(assets), ..self.releases.pins() });
    }
    /// Pins the SDK integrity of `archive`, the fixture SDK tarball's bytes.
    pub(crate) fn pin_sdk(&self, archive: &[u8]) -> String {
        let integrity = format!("sha512-{}", base64::engine::general_purpose::STANDARD.encode(Sha512::digest(archive)));
        self.releases.pin(crate::release_http::Pins { omp_sdk_integrity: integrity.clone().into(), ..self.releases.pins() });
        integrity
    }
}

// Tests that run `sh` scripts as stand-in executables, or need file links,
// FIFOs or Unix sockets, are Unix only; the rest run on Windows too.
#[cfg(test)]
mod tests {
    use super::*;

    const SDK_TARBALL: &str = "https://registry.npmjs.org/@oh-my-pi/pi-coding-agent/-/pi-coding-agent-18.8.7.tgz";

    /// A shell running `script` as one process: a grandchild would hold the
    /// pipes open past the kill.
    fn shell(script: &str) -> tokio::process::Command {
        let mut command = if cfg!(windows) { tokio::process::Command::new("powershell") } else { tokio::process::Command::new("sh") };
        if cfg!(windows) { command.args(["-NoProfile", "-NonInteractive", "-Command"]); } else { command.arg("-c"); }
        command.arg(script).stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::piped()).kill_on_drop(true);
        command
    }

    /// A failed or hung command's error says which program, how it ended and
    /// when, with a diagnostic ID; its arguments and stderr, credential-shaped
    /// or not, reach only the private log, redacted there as a best effort.
    #[tokio::test]
    async fn native_command_errors_publish_no_arguments_or_stderr() {
        let hang = if cfg!(windows) { "[Console]::Error.WriteLine('installing password: hunter2-secret'); Start-Sleep 120" } else { "echo installing password: hunter2-secret >&2; exec sleep 30" };
        // PowerShell takes a second or more to start, and over 10 s on a loaded CI runner.
        let limit = Duration::from_secs(if cfg!(windows) { 30 } else { 1 });
        let args = ["visible-argument".to_owned(), "--registry=https://user:hunter2@registry.example/".to_owned()];
        let error = child_output(shell(hang).spawn().unwrap(), NativeCommand::new(Path::new("/private/omp"), &args), limit, 1024).await.unwrap_err();
        assert_eq!(error.failure, NativeFailure::TimedOut(limit));
        assert!(error.elapsed >= limit, "{:?}", error.elapsed);
        let shown = error.to_string();
        assert!(shown.starts_with(&format!("Private native command timed out (limit {limit:?}) after ")), "{shown}");
        assert!(shown.ends_with(&format!(": omp with 2 arguments (diagnostic {} in the server log)", error.diagnostic)), "{shown}");
        for private in ["installing", "hunter2", "visible-argument", "registry", "private"] {
            assert!(!shown.contains(private), "{private:?} published: {shown}");
        }
        let entry = logged_diagnostic(&error.diagnostic).expect("a log entry for the diagnostic");
        for detail in ["installing password: [redacted]", "visible-argument", "https://registry.example/"] {
            assert!(entry.contains(detail), "{detail:?} missing from {entry}");
        }
        assert!(!entry.contains("hunter2"), "{entry}");

        let fail = if cfg!(windows) {
            "[Console]::Error.WriteLine('first'); [Console]::Error.WriteLine('token: opaque-credential'); exit 3"
        } else { "echo first >&2; echo token: opaque-credential >&2; exit 3" };
        let error = child_output(shell(fail).spawn().unwrap(), NativeCommand::new(Path::new("omp"), &["--version".into()]), Duration::from_secs(30), 1024).await.unwrap_err();
        assert_eq!(error.failure, NativeFailure::Exited(NativeExit::Code(3)));
        let shown = error.to_string();
        assert!(shown.starts_with("Private native command failed with exit code 3;"), "{shown}");
        assert!(shown.contains(": omp with 1 argument (diagnostic"), "{shown}");
        assert!(!shown.contains("first") && !shown.contains("opaque") && !shown.contains("--version"), "{shown}");
        let entry = logged_diagnostic(&error.diagnostic).expect("a log entry for the diagnostic");
        assert!(entry.contains("first") && !entry.contains("opaque-credential"), "{entry}");

        #[cfg(unix)]
        {
            let error = child_output(shell("kill -9 $$").spawn().unwrap(), NativeCommand::new(Path::new("omp"), &[]), Duration::from_secs(30), 1024).await.unwrap_err();
            assert_eq!(error.failure, NativeFailure::Exited(NativeExit::Signal(9)));
            assert!(error.to_string().contains("ended by signal 9"), "{error}");
        }

        // Readiness and resume checks publish only the diagnostic ID too.
        let shown = with_stderr("Native readiness stream ended".into(), "password: hunter2-secret");
        assert!(shown.starts_with("Native readiness stream ended (diagnostic ") && !shown.contains("hunter2"), "{shown}");
        assert_eq!(with_stderr("Native readiness stream ended".into(), ""), "Native readiness stream ended");
    }

    #[test]
    fn failure_reports_redact_credentials() {
        assert_eq!(redact_secrets("GET https://user:pw@host.example/a?b failed"), "GET https://host.example/a?b failed");
        assert_eq!(redact_secrets("--api-key sk-live1234567890 --token=abc"), "--api-key [redacted] --token=[redacted]");
        assert_eq!(redact_secrets("Authorization: Bearer abc.def"), "Authorization: [redacted] [redacted]");
        assert_eq!(redact_secrets("using glpat-0123456789abcdef\n\n  next line  "), "using [redacted] | next line");
        assert_eq!(redact_secrets("bun install v1.3.0 (resolving 12 packages)"), "bun install v1.3.0 (resolving 12 packages)");
    }

    /// Quoted and JSON values are masked whole, and a command line is
    /// redacted before it is bounded, so a long argument keeps the context
    /// that identifies its credential.
    #[test]
    fn redaction_masks_quoted_json_and_long_values() {
        for (text, shown) in [
            ("password: \"alpha beta\" next", "password: [redacted] next"),
            ("password: 'alpha beta gamma' next", "password: [redacted] next"),
            ("password=\"alpha beta\" next", "password=[redacted] next"),
            ("password: \"unterminated alpha beta", "password: [redacted]"),
            ("{\"error\":\"x\",\"token\":\"y-credential\"}", "{\"error\":\"x\",\"token\":\"[redacted]\"}"),
            ("{\"token\": \"two words\", \"ok\": 1}", "{\"token\": [redacted] \"ok\": 1}"),
            ("{\"api_key\":12345,\"n\":2}", "{\"api_key\"=[redacted]"),
        ] {
            let redacted = redact_secrets(text);
            assert_eq!(redacted, shown, "{text:?}");
            for secret in ["alpha", "beta", "y-credential", "two", "words", "12345"] {
                assert!(!redacted.contains(secret), "{secret:?} kept in {redacted:?}");
            }
        }
        let long = NativeCommand::new(Path::new("omp"), &[format!("--registry=https://user:hunter2@{}.example/", "h".repeat(5000))]);
        assert!(!long.logged.contains("hunter2") && long.logged.len() <= LOGGED_COMMAND + '…'.len_utf8(), "{}", &long.logged[..120]);
        assert!(long.logged.starts_with("omp --registry=https://hhh"), "{}", &long.logged[..120]);
    }

    /// Any run of whitespace separates a label from its value, and only a
    /// value clears the pending mask.
    #[test]
    fn redaction_survives_whitespace_and_separator_forms() {
        for (text, shown) in [
            ("password:  opaque-credential", "password: [redacted]"),
            ("password:\topaque-credential", "password: [redacted]"),
            ("password: \t \u{a0} opaque-credential", "password: [redacted]"),
            ("token=  opaque-credential", "token= [redacted]"),
            ("token\t=\topaque-credential", "token = [redacted]"),
            ("password : opaque-credential", "password : [redacted]"),
            ("token=opaque-credential", "token=[redacted]"),
            ("api_key:opaque-credential", "api_key=[redacted]"),
            ("--api-key\t\topaque-credential", "--api-key [redacted]"),
            ("password:\nopaque-credential", "password: | [redacted]"),
            ("Authorization:  Bearer\topaque-credential", "Authorization: [redacted] [redacted]"),
        ] {
            assert_eq!(redact_secrets(text), shown, "{text:?}");
        }
    }

    /// The bound drops whole lines that were redacted as they arrived: a
    /// credential never loses the label in front of it to the cut.
    #[test]
    fn stderr_tail_redacts_lines_before_it_drops_any() {
        let credential = "c".repeat(2048);
        let mut tail = RedactedTail::default();
        tail.push(format!("token={credential}\n").as_bytes());
        assert_eq!(tail.finish(), "token=[redacted]");

        // A label in one read and its value in the next.
        let mut tail = RedactedTail::default();
        for chunk in ["noise\npass", "word:  ", credential.as_str(), "\ndone"] { tail.push(chunk.as_bytes()); }
        assert_eq!(tail.finish(), "noise | password: [redacted] | done");

        // A credential straddling where a byte cut would land: 2,048 bytes
        // back from the end falls inside it.
        let mut tail = RedactedTail::default();
        let filler = "f".repeat(1500);
        tail.push(format!("{filler}\n{filler}\npassword: {}\nlast\n", "s".repeat(1500)).as_bytes());
        let shown = tail.finish();
        assert_eq!(shown, format!("{filler} | password: [redacted] | last"));

        // A line too long to redact whole is omitted, with what follows on
        // it, and the next value is masked: the omitted start may have named it.
        let mut tail = RedactedTail::default();
        tail.push(b"token: ");
        tail.push("x".repeat(STDERR_LINE + 1).as_bytes());
        tail.push(b"still the same line\nnext-credential\nplain\n");
        assert_eq!(tail.finish(), format!("[a line over {STDERR_LINE} bytes omitted] | [redacted] | plain"));

        // A mask pending before an omitted line survives it.
        let mut tail = RedactedTail::default();
        tail.push(b"password:\n");
        tail.push("y".repeat(STDERR_LINE + 1).as_bytes());
        tail.push(b"\nnext-credential\n");
        assert_eq!(tail.finish(), format!("password: | [a line over {STDERR_LINE} bytes omitted] | [redacted]"));
    }


    #[test]
    fn published_checksums_select_exactly_the_platform_binary() {
        let digest = "D".repeat(64);
        let sums = format!("{}  omp-linux-x64.sig\n{digest} *omp-linux-x64\n{}  omp-darwin-arm64\n", "a".repeat(64), "b".repeat(64));
        assert_eq!(published_digest(&sums, "omp-linux-x64").unwrap(), "d".repeat(64));
        assert!(published_digest(&sums, "omp-linux-arm64").is_err(), "absent binary");
        assert!(published_digest(&format!("{sums}{digest}  omp-linux-x64\n"), "omp-linux-x64").is_err(), "ambiguous listing");
        assert!(published_digest("abc  omp-linux-x64\n", "omp-linux-x64").is_err(), "malformed digest");
    }

    /// Upstream identity is resolved at install time; changed bytes fail closed.
    #[tokio::test]
    async fn upstream_executable_is_verified_before_publication() {
        use crate::release_http::Reply;
        let data = tempfile::tempdir().unwrap();
        let managed = ManagedRuntime::new(data.path());
        let name = platform_asset().unwrap();
        let bytes = b"pinned official executable".to_vec();
        managed.pin_release("18.13.3", &hex(&Sha256::digest(&bytes)));
        let download = format!("https://github.com/can1357/oh-my-pi/releases/download/v18.13.3/{name}");
        let binary = managed.fixture_binary().unwrap();
        managed.releases.script(&download, Reply::ok(b"tampered official executable".to_vec()));
        let error = managed.prepare_binary(&CancellationToken::new(), |_| {}).await.unwrap_err();
        assert_eq!(error.message, "Official executable checksum or size mismatch; previous runtime retained");
        assert!(!managed.binary_path(&binary).exists(), "mismatched bytes are never published");
        managed.releases.script(&download, Reply::ok(bytes.clone()));
        let mut announced = None;
        // The SDK archive is offline: preparation stops after the executable.
        managed.prepare_binary(&CancellationToken::new(), |version| announced = Some(version.to_owned())).await.unwrap_err();
        assert_eq!(announced.as_deref(), Some("18.13.3"));
        assert_eq!(std::fs::read(managed.binary_path(&binary)).unwrap(), bytes);
        assert_eq!(managed.releases.requests(&download), 2);
        assert_eq!(managed.releases.requests(&format!("{REPOSITORY}/releases/latest")), 2);
    }

    /// Upstream past the qualified line resolves to the newest stable release
    /// below the ceiling; below it, npm is never asked.
    #[tokio::test]
    async fn releases_past_the_ceiling_resolve_to_the_newest_supported_one() {
        use crate::release_http::Reply;
        let managed = ManagedRuntime::new(tempfile::tempdir().unwrap().path());
        let latest = format!("{REPOSITORY}/releases/latest");
        let versions = "https://registry.npmjs.org/@oh-my-pi/pi-coding-agent";
        managed.releases.script(&latest, Reply::redirect(&format!("{REPOSITORY}/releases/tag/v19.0.1")));
        assert_eq!(managed.latest_version().await.unwrap(), "19.0.1");
        assert_eq!(managed.releases.requests(versions), 0);
        managed.releases.script(&latest, Reply::redirect(&format!("{REPOSITORY}/releases/tag/v19.1.0")));
        let document = json!({"versions":{"18.22.2":{},"19.0.0":{},"19.0.1":{},"19.0.2-rc.1":{},"19.1.0":{},"20.0.0":{}}});
        managed.releases.script(versions, Reply::ok(serde_json::to_vec(&document).unwrap()));
        assert_eq!(managed.latest_version().await.unwrap(), "19.0.1");
        managed.releases.script(versions, Reply::ok(serde_json::to_vec(&json!({"versions":{"19.1.0":{}}})).unwrap()));
        assert_eq!(managed.latest_version().await.unwrap_err().message, "No supported official OMP release");
    }

    fn sdk_integrity(body: &[u8]) -> String {
        format!("sha512-{}", base64::engine::general_purpose::STANDARD.encode(Sha512::digest(body)))
    }
    fn sdk_metadata(body: &[u8]) -> Value {
        json!({"name":"@oh-my-pi/pi-coding-agent","version":"18.8.7","dist":{"tarball":SDK_TARBALL,"integrity":sdk_integrity(body)}})
    }

    fn sdk_response(status: u16, url: &str, body: &'static str) -> reqwest::Response {
        use reqwest::ResponseBuilderExt;
        axum::http::Response::builder().status(status).url(reqwest::Url::parse(url).unwrap()).body(body).unwrap().into()
    }

    #[test]
    fn sdk_archive_requires_exact_package_origin_version_and_pinned_sha512() {
        let metadata = sdk_metadata(b"official archive");
        let pinned = sdk_integrity(b"official archive");
        let (tarball, expected) = sdk_archive_identity(&metadata, "18.8.7", &pinned).unwrap();
        assert_eq!(tarball, SDK_TARBALL);
        assert_eq!(expected.as_slice(), Sha512::digest(b"official archive").as_slice());
        for url in [
            "http://registry.npmjs.org/@oh-my-pi/pi-coding-agent/-/pi-coding-agent-18.8.7.tgz",
            "https://registry.npmjs.org.attacker.example/@oh-my-pi/pi-coding-agent/-/pi-coding-agent-18.8.7.tgz",
            "https://registry.npmjs.org:444/@oh-my-pi/pi-coding-agent/-/pi-coding-agent-18.8.7.tgz",
            "https://user@registry.npmjs.org/@oh-my-pi/pi-coding-agent/-/pi-coding-agent-18.8.7.tgz",
            "https://github.com/can1357/oh-my-pi/releases/download/v18.8.7/sdk.tgz",
            "https://registry.npmjs.org/@oh-my-pi/pi-coding-agent/-/pi-coding-agent-18.8.6.tgz",
            "https://registry.npmjs.org/@oh-my-pi/pi-coding-agent/-/pi-coding-agent-18.8.7.tgz?cache=18.8.7",
        ] {
            let mut invalid = metadata.clone();
            invalid["dist"]["tarball"] = url.into();
            assert!(sdk_archive_identity(&invalid, "18.8.7", &pinned).unwrap_err().contains("URL"), "{url}");
        }
        for (field, value) in [("name", "another-package"), ("version", "18.8.6")] {
            let mut invalid = metadata.clone();
            invalid[field] = value.into();
            assert!(sdk_archive_identity(&invalid, "18.8.7", &pinned).is_err());
        }
        for integrity in ["sha256-ZGlnaWVzdA==", "sha512-", "sha512-ZGlnaWVzdA==", "sha512-%%%"] {
            let mut invalid = metadata.clone();
            invalid["dist"]["integrity"] = integrity.into();
            assert!(sdk_archive_identity(&invalid, "18.8.7", integrity).is_err(), "a malformed integrity fails even when pinned: {integrity}");
        }
        let mut invalid = metadata.clone();
        let long = format!("sha512-{}", base64::engine::general_purpose::STANDARD.encode([0; 65]));
        invalid["dist"]["integrity"] = long.clone().into();
        assert!(sdk_archive_identity(&invalid, "18.8.7", &long).is_err());
        // npm publishing other bytes under the version fails closed.
        let republished = sdk_metadata(b"republished archive");
        assert!(sdk_archive_identity(&republished, "18.8.7", &pinned).is_err());
        assert!(sdk_archive_identity(&metadata, "18.8.7-rc.1", &pinned).is_err());
    }

    #[tokio::test(start_paused = true)]
    async fn sdk_archive_waits_for_npm_publication_then_verifies_the_same_exact_digest() {
        let metadata = sdk_metadata(b"official archive");
        let (tarball, expected) = sdk_archive_identity(&metadata, "18.8.7", &sdk_integrity(b"official archive")).unwrap();
        let cancel = CancellationToken::new();
        let start = tokio::time::Instant::now();
        let mut requests = 0;
        let response = sdk_archive_response(tarball, &cancel, || {
            requests += 1;
            std::future::ready(reqwest::Result::Ok(if requests < 3 {
                sdk_response(404, tarball, "{\"error\":\"Not found\"}")
            } else { sdk_response(200, tarball, "official archive") }))
        }).await.unwrap();
        assert_eq!(requests, 3);
        assert_eq!(start.elapsed(), SDK_PUBLICATION_POLL * 2);
        let data = tempfile::tempdir().unwrap();
        let archive = data.path().join("official-package.tgz");
        save_npm_archive(response, &archive, &expected, &cancel, SDK_ARCHIVE_LIMIT).await.unwrap();
        assert_eq!(std::fs::read(archive).unwrap(), b"official archive");
    }

    #[tokio::test(start_paused = true)]
    async fn sdk_archive_publication_wait_is_bounded_and_never_installs_a_404_body() {
        let cancel = CancellationToken::new();
        let start = tokio::time::Instant::now();
        let mut requests = 0;
        let error = sdk_archive_response(SDK_TARBALL, &cancel, || {
            requests += 1;
            std::future::ready(reqwest::Result::Ok(sdk_response(404, SDK_TARBALL, "{\"error\":\"Not found\"}")))
        }).await.unwrap_err();
        assert!(error.message.contains("publication pending (HTTP 404)"));
        assert!(error.message.contains("previous runtime retained"));
        assert_eq!(start.elapsed(), SDK_PUBLICATION_WAIT);
        assert_eq!(requests, SDK_PUBLICATION_WAIT.as_secs() / SDK_PUBLICATION_POLL.as_secs());
    }

    #[tokio::test(start_paused = true)]
    async fn sdk_archive_does_not_retry_other_statuses_or_follow_redirects() {
        let cancel = CancellationToken::new();
        for status in [301, 302, 307, 401, 403, 429, 500, 503] {
            let mut requests = 0;
            let error = sdk_archive_response(SDK_TARBALL, &cancel, || {
                requests += 1;
                std::future::ready(reqwest::Result::Ok(sdk_response(status, SDK_TARBALL, "do-not-report-response-body")))
            }).await.unwrap_err();
            assert_eq!(requests, 1);
            assert!(error.message.starts_with(&format!("Official SDK archive refused (HTTP {status})")), "{error}");
            // Only a 429 is a rate limit without headers; it keeps its reset for the retry.
            assert_eq!(error.retry_at_ms.is_some(), status == 429, "{status}");
            assert!(!error.message.contains("do-not-report"));
        }
        // npm's 403 with an exhausted quota is a rate limit too.
        let limited = || -> reqwest::Response {
            use reqwest::ResponseBuilderExt;
            axum::http::Response::builder().status(403).url(reqwest::Url::parse(SDK_TARBALL).unwrap())
                .header("x-ratelimit-remaining", "0").header("x-ratelimit-reset", "4102444800").body("").unwrap().into()
        };
        let error = sdk_archive_response(SDK_TARBALL, &cancel, || std::future::ready(reqwest::Result::Ok(limited()))).await.unwrap_err();
        assert_eq!(error.retry_at_ms, Some(4_102_444_800_000));
        let error = sdk_archive_response(SDK_TARBALL, &cancel, || {
            std::future::ready(reqwest::Result::Ok(sdk_response(200, "https://github.com/other/archive?private-value", "official archive")))
        }).await.unwrap_err();
        assert_eq!(error.message, "Unexpected official SDK archive response URL");
        let request = sdk_client().unwrap().get(SDK_TARBALL).build().unwrap();
        assert_eq!(request.url().as_str(), SDK_TARBALL);
        assert!(!request.headers().contains_key(reqwest::header::AUTHORIZATION));
        assert!(!request.headers().contains_key(reqwest::header::COOKIE));
    }

    #[tokio::test(start_paused = true)]
    async fn sdk_archive_connection_errors_are_not_publication_retries() {
        let cancel = CancellationToken::new();
        let mut requests = 0;
        let error = sdk_archive_response(SDK_TARBALL, &cancel, || {
            requests += 1;
            std::future::ready(Err(sdk_client().unwrap().get("invalid-url").build().unwrap_err()))
        }).await.unwrap_err();
        assert_eq!(requests, 1);
        assert_eq!(error.message, "Official SDK archive unavailable");
    }

    #[tokio::test(start_paused = true)]
    async fn sdk_archive_stalled_publication_request_expires_at_the_same_deadline() {
        let cancel = CancellationToken::new();
        let start = tokio::time::Instant::now();
        let mut requests = 0;
        let error = sdk_archive_response(SDK_TARBALL, &cancel, || {
            requests += 1;
            let attempt = requests;
            async move {
                if attempt == 1 { Ok(sdk_response(404, SDK_TARBALL, "not found")) }
                else { std::future::pending::<reqwest::Result<reqwest::Response>>().await }
            }
        }).await.unwrap_err();
        assert_eq!(requests, 2);
        assert_eq!(start.elapsed(), SDK_PUBLICATION_WAIT);
        assert!(error.message.contains("publication pending (HTTP 404)"));
    }

    #[tokio::test(start_paused = true)]
    async fn sdk_archive_publication_and_streaming_honor_cancellation() {
        let cancel = CancellationToken::new();
        let start = tokio::time::Instant::now();
        let mut requests = 0;
        let error = sdk_archive_response(SDK_TARBALL, &cancel, || {
            requests += 1;
            cancel.cancel();
            std::future::ready(reqwest::Result::Ok(sdk_response(404, SDK_TARBALL, "not found")))
        }).await.unwrap_err();
        assert_eq!(requests, 1);
        assert_eq!(start.elapsed(), Duration::ZERO);
        assert_eq!(error.message, "Official SDK preparation cancelled");
        let data = tempfile::tempdir().unwrap();
        let expected: [u8; 64] = Sha512::digest(b"official archive").into();
        save_npm_archive(sdk_response(200, SDK_TARBALL, "official archive"), &data.path().join("archive.tgz"), &expected, &cancel, SDK_ARCHIVE_LIMIT).await.unwrap_err();
        assert!(!data.path().join("archive.tgz").exists());
    }

    /// Runs `work` on this (current-thread) runtime until its I/O reaches
    /// `gate`, which holds it there as a stalled disk would, then proves that
    /// another task still runs before releasing it. I/O on the async worker
    /// would block this thread at the gate, so nothing else could run until
    /// the hang guard let it go: ordering decides, not a tick count, which a
    /// loaded host can starve without any I/O on this thread.
    async fn progress_while_held<T>(gate: &GateHold, work: impl Future<Output = T>) -> T {
        use std::sync::atomic::{AtomicBool, Ordering};
        let let_go = Arc::new(AtomicBool::new(false));
        let (finished, stop) = std::sync::mpsc::channel::<()>();
        // A hang guard only: it frees a gate that blocked this thread and records that it did.
        let guard = std::thread::spawn({
            let (gate, let_go) = (gate.shared(), let_go.clone());
            move || if stop.recv_timeout(Duration::from_secs(30)).is_err() {
                let_go.store(true, Ordering::SeqCst);
                gate.release();
            }
        });
        let mut work = std::pin::pin!(work);
        let progressed = tokio::select! {
            biased;
            () = gate.entered() => {
                tokio::spawn(async {}).await.expect("an unrelated task runs while the I/O is held");
                !let_go.load(Ordering::SeqCst)
            }
            _ = &mut work => false,
        };
        let _ = finished.send(());
        guard.join().unwrap();
        assert!(gate.reached(), "the I/O never reached its gate");
        assert!(progressed, "stalled I/O stopped the async worker until the hang guard released it");
        gate.release();
        work.await
    }

    /// Archive writes and their fsync never run on the async worker
    /// (PERFORMANCE.md section 4): the runtime keeps running while a write stalls.
    #[tokio::test]
    async fn sdk_archive_writes_stay_off_the_async_worker() {
        let data = tempfile::tempdir().unwrap();
        let expected: [u8; 64] = Sha512::digest(b"official archive").into();
        let archive = data.path().join("archive.tgz");
        let gate = WriteGate::hold(data.path());
        let saved = progress_while_held(&gate, save_npm_archive(sdk_response(200, SDK_TARBALL, "official archive"), &archive, &expected, &CancellationToken::new(), SDK_ARCHIVE_LIMIT)).await;
        saved.unwrap();
        assert_eq!(std::fs::read(&archive).unwrap(), b"official archive");
    }

    /// Stops at the child boundary: preparation tests never start a process.
    #[derive(Debug, Default)]
    struct NoChild(std::sync::atomic::AtomicUsize);
    #[async_trait::async_trait]
    impl Launcher for NoChild {
        async fn launch(&self, _: LaunchCommand) -> std::result::Result<Child, noli_protocol::AgentError> {
            self.0.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            Err(noli_protocol::AgentError::Input { message: "test child boundary".into() })
        }
    }
    fn launch_command(cwd: &Path) -> LaunchCommand {
        LaunchCommand { binary: None, args: vec![], working_dir: cwd.into(), env: vec![], env_remove: vec![] }
    }

    /// Launch preparation writes the selected generation (#353). Once it has
    /// started, cancelling its waiter must not end activation exclusion: the
    /// updater's writer, and so its generation copy, waits until preparation
    /// finishes, and no child starts.
    #[tokio::test]
    async fn cancelled_launch_keeps_activation_excluded_until_started_preparation_finishes() {
        for owner in ["session launch", "snapshot preparation", "snapshot launch"] {
            let data = tempfile::tempdir().unwrap();
            seed_fixture(data.path());
            let managed = ManagedRuntime::new(data.path());
            let agent = managed.profile_paths("default").unwrap().agent_dir;
            let base = Arc::new(NoChild::default());
            let (gate, waiter, last_write) = match owner {
                "session launch" => {
                    let launcher = managed.launcher("default", base.clone(), vec![], false).unwrap();
                    let gate = WriteGate::hold(&agent);
                    let command = launch_command(data.path());
                    (gate, tokio::spawn(async move { drop(launcher.launch(command).await); }), agent.join("noli-managed.yml"))
                }
                "snapshot preparation" => {
                    let gate = WriteGate::hold(&agent);
                    let (managed, base) = (managed.clone(), base.clone());
                    (gate, tokio::spawn(async move { drop(managed.snapshot_launcher("default", base, vec![], true).await); }), agent.join("noli-empty.yml"))
                }
                _ => {
                    let (_, _, launcher) = managed.snapshot_launcher("default", base.clone(), vec![], true).await.unwrap();
                    let gate = WriteGate::hold(&agent);
                    let command = launch_command(data.path());
                    // The task owns the only handle to this pinned launcher and its lease.
                    (gate, tokio::spawn(async move { drop(launcher.launch(command).await); }), agent.join("noli-managed.yml"))
                }
            };
            tokio::time::timeout(Duration::from_secs(30), gate.entered()).await.unwrap_or_else(|_| panic!("{owner}: preparation never started"));
            waiter.abort();
            assert!(waiter.await.unwrap_err().is_cancelled(), "{owner}");
            assert!(managed.activation.clone().try_write_owned().is_err(), "{owner}: cancelling the waiter released exclusion while preparation ran");
            let writer = tokio::spawn(managed.activation.clone().write_owned());
            gate.release();
            let exclusive = tokio::time::timeout(Duration::from_secs(30), writer).await.unwrap_or_else(|_| panic!("{owner}: exclusion outlived preparation")).unwrap();
            assert!(last_write.is_file(), "{owner}: the writer was admitted before preparation finished");
            assert_eq!(base.0.load(std::sync::atomic::Ordering::SeqCst), 0, "{owner}: a cancelled launch started a child");
            drop(exclusive);
        }
    }

    /// Preparation still queued when its waiter is cancelled never runs: no
    /// generation writes, no child, and its lease ends with the discarded job.
    #[test]
    fn cancelled_queued_launch_preparation_never_runs() {
        let runtime = tokio::runtime::Builder::new_current_thread().enable_all().max_blocking_threads(1).build().unwrap();
        let data = tempfile::tempdir().unwrap();
        seed_fixture(data.path());
        let managed = ManagedRuntime::new(data.path());
        let agent = managed.profile_paths("default").unwrap().agent_dir;
        let base = Arc::new(NoChild::default());
        let launcher = managed.launcher("default", base.clone(), vec![], false).unwrap();
        let command = launch_command(data.path());
        runtime.block_on(async {
            let (release, blocked) = std::sync::mpsc::channel::<()>();
            let (ready, started) = tokio::sync::oneshot::channel();
            let blocker = tokio::task::spawn_blocking(move || {
                let _ = ready.send(());
                let _ = blocked.recv(); // Sender drop also releases this on assertion failure.
            });
            started.await.unwrap();
            let (entered, polled) = tokio::sync::oneshot::channel();
            let waiter = tokio::spawn(async move {
                let _ = entered.send(());
                drop(launcher.launch(command).await);
            });
            // On this current-thread runtime the launch ran until it awaited
            // its job, queued behind the sole blocking thread.
            polled.await.unwrap();
            assert!(!agent.exists(), "launch preparation ran on the async worker");
            waiter.abort();
            assert!(waiter.await.unwrap_err().is_cancelled());
            release.send(()).unwrap();
            blocker.await.unwrap();
            // The pool runs jobs in order: the cancelled one was discarded first.
            tokio::task::spawn_blocking(|| ()).await.unwrap();
            assert!(!agent.exists(), "cancelled queued preparation ran");
            assert_eq!(base.0.load(std::sync::atomic::Ordering::SeqCst), 0);
            assert!(managed.activation.try_write().is_ok(), "the discarded job kept its lease");
        });
    }

    /// A cancelled download stops its writer, skipping queued chunks, before it
    /// returns, so a newer attempt alone owns the archive path. Covers a writer
    /// with nothing queued and one whose queue is full (the sender waiting).
    #[tokio::test]
    async fn cancelled_sdk_download_stops_its_writer_before_a_newer_attempt() {
        use futures::StreamExt;
        for chunks in [1_usize, 12] {
            let data = tempfile::tempdir().unwrap();
            let archive = data.path().join("official-package.tgz");
            // Serve `chunks` chunks, then never finish the body.
            let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
            let address = listener.local_addr().unwrap();
            let app = axum::Router::new().route("/", axum::routing::get(move || async move {
                axum::body::Body::from_stream(futures::stream::iter((0..chunks).map(|_| Ok::<_, std::io::Error>(axum::body::Bytes::from(vec![1_u8; 64 * 1024]))))
                    .chain(futures::stream::pending()))
            }));
            let server = tokio::spawn(async move { axum::serve(listener, app).await });
            let gate = WriteGate::hold(data.path());
            let cancel = CancellationToken::new();
            let response = reqwest::Client::new().get(format!("http://{address}/")).send().await.unwrap();
            let mut first = tokio::spawn({
                let (archive, cancel) = (archive.clone(), cancel.clone());
                async move { save_npm_archive(response, &archive, &[0; 64], &cancel, SDK_ARCHIVE_LIMIT).await }
            });
            gate.entered().await;
            // Let the rest of the body fill the writer's queue.
            tokio::time::sleep(Duration::from_millis(100)).await;
            cancel.cancel();
            assert!(tokio::time::timeout(Duration::from_millis(300), &mut first).await.is_err(),
                "the cancelled attempt returned while its writer was still writing (chunks={chunks})");
            gate.release();
            tokio::time::timeout(Duration::from_secs(5), first).await.expect("the attempt ends once its writer stops").unwrap().unwrap_err();
            assert_eq!(gate.written(), 0, "chunks were written after cancellation (chunks={chunks})");
            let expected: [u8; 64] = Sha512::digest(b"newer archive").into();
            save_npm_archive(sdk_response(200, SDK_TARBALL, "newer archive"), &archive, &expected, &CancellationToken::new(), SDK_ARCHIVE_LIMIT).await.unwrap();
            assert_eq!(std::fs::read(&archive).unwrap(), b"newer archive");
            assert_eq!(std::fs::read_dir(data.path()).unwrap().count(), 1, "a partial archive remains (chunks={chunks})");
            server.abort();
        }
    }

    /// Re-verifying a cached executable digests the whole binary; that and the
    /// Bun shim write run on the blocking pool while the runtime keeps running.
    #[tokio::test]
    async fn cached_executable_verification_stays_off_the_async_worker() {
        let data = tempfile::tempdir().unwrap();
        let managed = ManagedRuntime::new(data.path());
        let bytes = b"cached official executable".to_vec();
        let binary = BinaryRelease { version: "18.6.0".into(), asset: platform_asset().unwrap(), sha256: hex(&Sha256::digest(&bytes)) };
        let path = managed.binary_path(&binary);
        create_private_dir(path.parent().unwrap()).unwrap();
        std::fs::write(&path, &bytes).unwrap();
        std::fs::write(path.parent().unwrap().join("sdk-ready.json"), b"{}").unwrap();
        managed.pin_release(&binary.version, &binary.sha256);
        let gate = WriteGate::hold(path.parent().unwrap());
        let prepared = progress_while_held(&gate, managed.prepare_binary(&CancellationToken::new(), |_| {})).await;
        assert_eq!(prepared.unwrap(), binary);
        assert!(path.parent().unwrap().join("bin").join(if cfg!(windows) { "bun.exe" } else { "bun" }).is_file());
    }

    /// Staging a candidate generation copies and fsyncs every state file; the
    /// copy runs on the blocking pool while the runtime keeps running.
    #[tokio::test]
    async fn generation_staging_copy_stays_off_the_async_worker() {
        let data = tempfile::tempdir().unwrap();
        let managed = ManagedRuntime::new(data.path());
        let active = selected(&managed);
        let sessions = managed.state_root(&active).join("agent/sessions");
        create_private_dir(&sessions).unwrap();
        for index in 0..3 { std::fs::write(sessions.join(format!("{index}.jsonl")), format!("{{\"index\":{index}}}\n")).unwrap(); }
        let gate = WriteGate::hold(&managed.directory);
        let staged = progress_while_held(&gate, managed.stage_generation("candidate".into(), Some(managed.state_root(&active)))).await;
        let root = staged.unwrap();
        assert!(root.join("xdg/data/omp").is_dir());
        assert_eq!(std::fs::read_dir(root.join("agent/sessions")).unwrap().count(), 3);
    }

    /// Activating a state generation copies each profile's native config,
    /// which still names the bundled directory of the generation it came from
    /// (#361). A profile changed before the fix names several earlier
    /// generations and lists every bundled skill as a conflict. Each refresh
    /// must publish all bundled skills the user's own skills don't claim.
    async fn bundled_skills_across_generations(data: &Path, config: &str) -> PathBuf {
        seed_fixture(data);
        let managed = ManagedRuntime::new(data);
        let mut selected = managed.selection().unwrap();
        let mut root = managed.state_root(&selected);
        let sdk = data.join("sdk-without-prompts");
        let agent = |root: &Path| ManagedRuntime::paths_at(root, "default").agent_dir;
        let bundled = |root: &Path| agent(root).join("noli-bundled-skills");
        let settings = |root: &Path| serde_yaml_ng::from_slice::<Value>(&std::fs::read(agent(root).join(config)).unwrap()).unwrap();
        let profile = agent(&root);
        create_private_dir(&profile).unwrap();
        // The user's own custom directory and skill folder each claim a bundled name.
        let custom = data.join("custom-skills");
        for (directory, name) in [(custom.join("takeover"), "takeover"), (profile.join("skills/council"), "council")] {
            std::fs::create_dir_all(&directory).unwrap();
            std::fs::write(directory.join("SKILL.md"), format!("---\nname: {name}\ndescription: The user's own {name}.\n---\nCustom\n")).unwrap();
        }
        let write_config = |directories: &[&Path]| {
            let directories: String = directories.iter().map(|directory| format!("    - {}\n", directory.display())).collect();
            std::fs::write(profile.join(config), format!("theme: dark\ndisabledExtensions:\n  - skill:full-send\nskills:\n  customDirectories:\n{directories}")).unwrap();
        };
        write_config(&[&custom]);
        managed.refresh_bundled_skills(&profile, &sdk);
        // Contaminate it as generation changes did before the fix: an earlier
        // generation still holds every bundled skill, the current one none.
        let published = PathBuf::from(settings(&root)["skills"]["customDirectories"][1].as_str().unwrap());
        let earlier = bundled(&managed.directory.join("generations/earlier/root"));
        create_private_dir(&earlier).unwrap();
        copy_state(&published, &earlier.join(published.file_name().unwrap())).unwrap();
        let empty = bundled(&root).join("0".repeat(64));
        create_private_dir(&empty).unwrap();
        write_config(&[&custom, &earlier.join(published.file_name().unwrap()), &empty]);
        std::fs::write(bundled(&root).join("conflicts.json"), r#"["babysit-pr","council","file-pr","full-send","full-stop","leaving-pr-comments","modernize","review-loop","takeover"]"#).unwrap();
        for generation in ["second", "third"] {
            root = managed.stage_generation(generation.into(), Some(root)).await.unwrap();
            selected.state_generation = generation.into();
            managed.publish(&selected).unwrap();
            managed.refresh_bundled_skills(&agent(&root), &sdk);
            let settings = settings(&root);
            let directories = settings["skills"]["customDirectories"].as_array().unwrap();
            assert_eq!(directories.len(), 2, "stale bundled references are dropped ({config}, {generation}): {directories:?}");
            assert_eq!(directories[0], json!(custom), "the custom directory is kept");
            let current = Path::new(directories[1].as_str().unwrap());
            assert_eq!(current.parent(), Some(bundled(&root).as_path()), "the bundled directory is in the new generation");
            let mut names: Vec<_> = std::fs::read_dir(current).unwrap().flatten().filter(|entry| entry.path().is_dir()).map(|entry| entry.file_name().into_string().unwrap()).collect();
            names.sort();
            assert_eq!(names, ["babysit-pr", "file-pr", "full-send", "full-stop", "leaving-pr-comments", "modernize", "review-loop"]);
            assert_eq!(std::fs::read_to_string(bundled(&root).join("conflicts.json")).unwrap(), r#"["council","takeover"]"#);
            assert_eq!(settings["disabledExtensions"], json!(["skill:full-send"]));
            assert_eq!(settings["theme"], "dark");
            assert!(!agent(&root).join(if config == "config.yml" { "config.yaml" } else { "config.yml" }).exists());
        }
        root
    }
    #[tokio::test]
    async fn bundled_skills_stay_bundled_across_generation_changes() {
        for config in ["config.yml", "config.yaml"] {
            let data = tempfile::tempdir().unwrap();
            bundled_skills_across_generations(data.path(), config).await;
        }
    }
    /// The same generation changes, listed by the official SDK as Settings → Skills does.
    #[cfg(unix)]
    #[tokio::test]
    #[ignore = "requires NOLI_TEST_OMP_SDK and NOLI_TEST_BUN exact private native release paths"]
    async fn exact_sdk_lists_bundled_skills_after_generation_changes() {
        use crate::native_workflows::{NativeSdk, NativeWorkflows};
        let package = PathBuf::from(std::env::var_os("NOLI_TEST_OMP_SDK").expect("official SDK package"));
        let binary = PathBuf::from(std::env::var_os("NOLI_TEST_BUN").expect("private Bun executable"));
        for config in ["config.yml", "config.yaml"] {
            let data = tempfile::tempdir().unwrap();
            let data = std::fs::canonicalize(data.path()).unwrap();
            let root = bundled_skills_across_generations(&data, config).await;
            write_atomic(&ManagedRuntime::paths_at(&root, "default").agent_dir.join("noli-empty.yml"), b"{}\n", 0o600).unwrap();
            let launcher: Arc<dyn Launcher> = Arc::new(ProfileLauncher { launcher: Arc::new(noli_adapter_omp::LocalLauncher::default()), binary: binary.clone(), sdk_root: package.clone(), root: root.clone(), profile: ManagedRuntime::native_profile("default"), config_files: vec![], tool_path: None, sdk: true });
            let sdk = Arc::new(NativeSdk::new(launcher.clone(), package.clone(), root.clone()).unwrap());
            let list = NativeWorkflows::new(launcher, sdk, root.clone()).execute("skills.list", &std::collections::BTreeMap::new(), false).await.unwrap();
            assert_eq!(list["conflicts"], json!(["council", "takeover"]), "{config}");
            let items = list["items"].as_array().unwrap();
            let bundled: Vec<_> = items.iter().filter(|item| item["source"] == "bundled").collect();
            assert_eq!(bundled.iter().map(|item| item["name"].as_str().unwrap()).collect::<Vec<_>>(), ["babysit-pr", "file-pr", "full-send", "full-stop", "leaving-pr-comments", "modernize", "review-loop"], "{config}");
            assert!(bundled.iter().all(|item| item["managed"] == true && item["removable"] == false));
            assert!(bundled.iter().all(|item| item["enabled"] == (item["name"] != "full-send")), "the disabled built-in stays disabled");
            assert!(items.iter().any(|item| item["name"] == "council" && item["source"] == "custom" && item["enabled"] == true), "the same-name custom skill wins");
        }
    }

    #[tokio::test]
    async fn sdk_archive_rejects_changed_bytes_before_the_installer() {
        let data = tempfile::tempdir().unwrap();
        let expected: [u8; 64] = Sha512::digest(b"official archive").into();
        save_npm_archive(sdk_response(200, SDK_TARBALL, "tampered archive"), &data.path().join("archive.tgz"), &expected, &CancellationToken::new(), SDK_ARCHIVE_LIMIT).await.unwrap_err();
        assert!(!data.path().join("archive.tgz").exists());
        assert!(!data.path().join("package.json").exists());
        assert!(!data.path().join("sdk-ready.json").exists());
    }

    #[tokio::test]
    #[ignore = "Downloads the public pinned npm archive; opt-in network smoke, no installation or package execution"]
    async fn sdk_archive_public_pinned_release_uses_production_origin_and_integrity_checks() {
        let data = tempfile::tempdir().unwrap();
        let client = sdk_client().unwrap();
        let pins = crate::release_http::FIXTURE_RELEASE;
        let metadata = bounded_json(&Releases::network(), &client, &format!("https://registry.npmjs.org/@oh-my-pi/pi-coding-agent/{}", pins.omp_version)).await.unwrap();
        let archive = data.path().join("official-package.tgz");
        download_sdk_archive(&Releases::network(), &client, &metadata, &pins.omp_version, &pins.omp_sdk_integrity, &archive, &CancellationToken::new()).await.unwrap();
        let mut bytes = [0; 2];
        std::fs::File::open(&archive).unwrap().read_exact(&mut bytes).unwrap();
        assert_eq!(bytes, [0x1f, 0x8b]);
        assert!(std::fs::metadata(archive).unwrap().len() <= SDK_ARCHIVE_LIMIT);
        assert!(!data.path().join("node_modules").exists());
        assert!(!data.path().join("package.json").exists());
    }

    #[cfg(unix)]
    #[tokio::test]
    #[ignore = "Downloads current official OMP and SDK, then runs them with an empty environment and temporary HOME"]
    async fn official_upstream_runtime_smoke() {
        const CHILD: &str = "NOLI_UPSTREAM_RUNTIME_SMOKE_CHILD";
        let data = tempfile::tempdir().unwrap();
        if std::env::var_os(CHILD).is_none() {
            let result = tokio::process::Command::new(std::env::current_exe().unwrap())
                .args(["--exact", "managed_omp::tests::official_upstream_runtime_smoke", "--ignored", "--nocapture"])
                .env_clear().env(CHILD, "1").env("HOME", data.path())
                .env("PATH", "/usr/bin:/bin:/usr/sbin:/sbin").current_dir(data.path())
                .stdin(Stdio::null()).kill_on_drop(true).output().await.unwrap();
            assert!(result.status.success(), "{}\n{}", String::from_utf8_lossy(&result.stdout), String::from_utf8_lossy(&result.stderr));
            eprintln!("{}", String::from_utf8_lossy(&result.stderr));
            return;
        }
        let mut managed = ManagedRuntime::new(data.path());
        managed.releases = Releases::network();
        let binary = managed.prepare_binary(&CancellationToken::new(), |_| {}).await.unwrap();
        let root = managed.stage_state("smoke").unwrap();
        let launcher = managed.candidate_launcher(&binary, &root, "smoke", Arc::new(noli_adapter_omp::LocalLauncher::default()), false);
        let version = output(&launcher, data.path(), vec!["--version".into()], Duration::from_secs(60), 64 * 1024).await.unwrap();
        let version = String::from_utf8(version).unwrap();
        let reported = semver::Version::parse(version.trim().strip_prefix("omp/").unwrap()).unwrap();
        assert_eq!(reported, semver::Version::parse(&binary.version).unwrap());
        assert!(!managed.directory.join("active.json").exists(), "qualification must not activate a runtime");
        eprintln!("OFFICIAL_OMP_VERIFIED {} (binary, SDK and embedded runtime)", binary.version);
    }

    #[cfg(unix)]
    #[test]
    fn historical_import_guard_is_read_only_and_fails_closed() {
        let data = tempfile::tempdir().unwrap();
        let managed = ManagedRuntime::new(data.path());
        assert!(managed.require_completed_historical_imports().is_ok());
        let directory = managed.directory.join("migrations");
        create_private_dir(&directory).unwrap();
        let path = directory.join("historical.json");
        let mut value = json!({"format":2,"id":uuid::Uuid::now_v7().to_string(),"preview":{"format":1,"profile_id":"stable"},"phase":"prepared"});
        for phase in ["prepared", "copying", "copied_needs_native_resume_validation", "unknown"] {
            value["phase"] = phase.into();
            let bytes = serde_json::to_vec(&value).unwrap();
            write_atomic(&path, &bytes, 0o600).unwrap();
            assert!(managed.require_completed_historical_imports().is_err());
            assert_eq!(std::fs::read(&path).unwrap(), bytes);
        }
        for phase in ["published", "cancelled"] {
            value["phase"] = phase.into();
            let bytes = serde_json::to_vec(&value).unwrap();
            write_atomic(&path, &bytes, 0o600).unwrap();
            assert!(managed.require_completed_historical_imports().is_ok());
            assert_eq!(std::fs::read(&path).unwrap(), bytes);
        }
        for malformed in [json!({"format":99}), json!({"format":2,"phase":"published"}), json!({"format":2,"id":uuid::Uuid::now_v7().to_string(),"phase":"published","preview":{"format":1,"profile_id":""}})] {
            write_atomic(&path, &serde_json::to_vec(&malformed).unwrap(), 0o600).unwrap();
            assert!(managed.require_completed_historical_imports().is_err());
        }
        write_atomic(&path, b"not-json", 0o600).unwrap();
        assert!(managed.require_completed_historical_imports().is_err());
        let linked = directory.join("linked.json");
        std::os::unix::fs::symlink(&path, &linked).unwrap();
        assert!(bounded_read(&linked).is_err());
    }
    #[test]
    fn historical_preview_requires_known_format_and_profile() {
        assert_eq!(historical_import_profile(&json!({"format":1,"profile_id":"stable"}), false).unwrap(), "stable");
        for value in [json!({"format":2,"profile_id":"stable"}), json!({"format":1}), json!({"format":1,"profile_id":""})] {
            assert!(historical_import_profile(&value, false).is_err());
        }
    }
    /// `path`, written with `/`, as an absolute path here: `C:\…` on
    /// Windows, where OMP records native paths.
    fn native(path: &str) -> String {
        if cfg!(windows) { format!("C:{}", path.replace('/', "\\")) } else { path.into() }
    }
    #[test]
    fn reference_rewrite_visits_every_array_and_object_after_first_change() {
        let mut value = serde_json::json!({
            "sessionFile": native("/old/sessions/first.jsonl"),
            "previousSessionFiles": [native("/old/sessions/a.jsonl"), native("/old/sessions/b.jsonl")],
            "nested": [{"artifactDir":native("/old/artifacts/a"), "blobPath":native("/old/blobs/a")}, {"statePath":native("/old/state/b")}],
            "id":"stable-native-id", "content":native("/old/message-text")
        });
        assert!(rewrite_value(&mut value, Path::new(&native("/old")), Path::new(&native("/new")), None));
        assert_eq!(value["sessionFile"], native("/new/sessions/first.jsonl"));
        assert_eq!(value["previousSessionFiles"], serde_json::json!([native("/new/sessions/a.jsonl"), native("/new/sessions/b.jsonl")]));
        assert_eq!(value["nested"][0]["artifactDir"], native("/new/artifacts/a"));
        assert_eq!(value["nested"][0]["blobPath"], native("/new/blobs/a"));
        assert_eq!(value["nested"][1]["statePath"], native("/new/state/b"));
        assert_eq!(value["id"], "stable-native-id");
        assert_eq!(value["content"], native("/old/message-text"));
    }
    #[test]
    fn large_jsonl_migration_streams_and_rewrites_only_structural_references() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("session.jsonl");
        let mut original = serde_json::to_vec(&serde_json::json!({"content":"unchanged","sessionFile":native("/old/session.jsonl")})).unwrap();
        original.push(b'\n');
        let mut file = std::fs::File::create(&path).unwrap();
        for _ in 0..128 { file.write_all(&original).unwrap(); }
        drop(file);
        assert!(std::fs::metadata(&path).unwrap().len() > 128);
        rewrite_jsonl_bounded(&path, Path::new(&native("/old")), Path::new(&native("/new")), 16_384, 128).unwrap();
        let migrated = std::fs::read_to_string(path).unwrap();
        assert_eq!(migrated.lines().count(), 128);
        for line in migrated.lines() {
            let line: Value = serde_json::from_str(line).unwrap();
            assert_eq!(line, serde_json::json!({"content":"unchanged","sessionFile":native("/new/session.jsonl")}));
        }
    }
    #[test]
    fn reference_rewrite_preserves_native_ids_and_message_text() {
        let mut value=serde_json::json!({"id":"stable","parentId":"branch","sessionFile":native("/old/sessions/a.jsonl"),"content":native("/old/sessions/a.jsonl")});
        assert!(rewrite_value(&mut value,Path::new(&native("/old")),Path::new(&native("/new")),None));
        assert_eq!(value["id"],"stable");assert_eq!(value["parentId"],"branch");assert_eq!(value["content"],native("/old/sessions/a.jsonl"));assert_eq!(value["sessionFile"],native("/new/sessions/a.jsonl"));
    }
    fn selected(managed:&ManagedRuntime)->Selection {
        let bytes=b"verified test artifact";
        let binary=BinaryRelease { version:"18.6.0".into(),asset:platform_asset().unwrap(),sha256:hex(&Sha256::digest(bytes)) };
        let path=managed.binary_path(&binary);
        create_private_dir(path.parent().unwrap()).unwrap();
        write_atomic(&path,bytes,0o700).unwrap();
        let value=Selection { format:1,id:"generation-one".into(),binary,bridge_version:crate::bridge_updates::FIXTURE_VERSION.into(),bridge_commit:"a".repeat(40),state_generation:"generation-one".into(),previous:None };
        create_private_dir(&managed.state_root(&value)).unwrap();
        managed.publish(&value).unwrap(); value
    }
    #[cfg(unix)]
    #[tokio::test]
    async fn cached_selection_refreshes_legacy_bun_command_without_changing_binary() {
        let data = tempfile::tempdir().unwrap();
        let managed = ManagedRuntime::new(data.path());
        let active = selected(&managed);
        let script = b"#!/bin/sh\nprintf '%s\\n' \"$@\"\n";
        let mut active = active;
        active.binary.sha256 = hex(&Sha256::digest(script));
        let verified_binary = managed.binary_path(&active.binary);
        create_private_dir(verified_binary.parent().unwrap()).unwrap();
        fixture_script(&verified_binary, script);
        managed.publish(&active).unwrap();
        let bin = verified_binary.parent().unwrap().join("bin");
        create_private_dir(&bin).unwrap();
        fixture_script(&bin.join("bun"), b"#!/bin/sh\nexit 9\n");
        assert_eq!(managed.selection().unwrap().id, active.id);
        let launcher: Arc<dyn Launcher> = Arc::new(noli_adapter_omp::LocalLauncher { binary: Some(bin.join("bun")), path: None });
        let stdout = output(&launcher, data.path(), vec!["run".into(), "project script".into()], Duration::from_secs(5), 1024).await.unwrap();
        assert_eq!(stdout, b"run\nproject script\n");
        assert_eq!(std::fs::read(&verified_binary).unwrap(), script);
        use std::os::unix::fs::PermissionsExt;
        assert_eq!(std::fs::metadata(bin.join("bun")).unwrap().permissions().mode() & 0o777, 0o700);
    }
    #[test]
    fn sdk_storage_counts_hardlinks_once_but_counts_distinct_files() {
        let data = tempfile::tempdir().unwrap();
        let path = data.path().join("package");
        let file = std::fs::File::create(&path).unwrap();
        file.set_len(1536 * 1024 * 1024).unwrap();
        drop(file);
        std::fs::hard_link(&path, data.path().join("cache-link")).unwrap();
        let mut bytes = 0;
        validate_sdk_tree(data.path(), data.path(), &mut bytes, &mut 0, &mut std::collections::HashSet::new(), 0, true).unwrap();
        assert_eq!(bytes, 1536 * 1024 * 1024);
        let extra = std::fs::File::create(data.path().join("distinct")).unwrap();
        extra.set_len(1024 * 1024 * 1024).unwrap();
        drop(extra);
        assert!(validate_sdk_tree(data.path(), data.path(), &mut 0, &mut 0, &mut std::collections::HashSet::new(), 0, true).unwrap_err().contains("storage limit"));
        // An unsettled walk still enforces the limit.
        assert!(validate_sdk_tree(data.path(), data.path(), &mut 0, &mut 0, &mut std::collections::HashSet::new(), 0, false).unwrap_err().contains("storage limit"));
    }
    #[test]
    fn sdk_entries_removed_by_a_running_installer_are_skipped_until_settled() {
        let data = tempfile::tempdir().unwrap();
        // An entry the installer listed, then renamed away before it was inspected.
        let vanished = data.path().join("node_modules/.tmp-1234");
        assert!(validate_sdk_tree(data.path(), &vanished, &mut 0, &mut 0, &mut std::collections::HashSet::new(), 1, false).is_ok());
        assert_eq!(validate_sdk_tree(data.path(), &vanished, &mut 0, &mut 0, &mut std::collections::HashSet::new(), 1, true).unwrap_err().to_string(), "Cannot inspect official SDK stage");
    }
    #[test]
    fn corrupted_cached_binary_blocks_restart_without_system_fallback() {
        let data=tempfile::tempdir().unwrap();let managed=ManagedRuntime::new(data.path());let active=selected(&managed);
        assert_eq!(managed.selection().unwrap().id,active.id);
        write_atomic(&managed.binary_path(&active.binary),b"corrupt artifact",0o700).unwrap();
        let restarted=ManagedRuntime::new(data.path());assert!(restarted.selection().is_err());
        assert!(data.path().join("managed-omp/active.json").is_file());
    }
    #[test]
    fn corrupt_selection_and_traversal_ids_are_never_adopted() {
        let data=tempfile::tempdir().unwrap();let managed=ManagedRuntime::new(data.path());let mut active=selected(&managed);
        active.state_generation="..".into();write_atomic(&managed.directory.join("active.json"),&serde_json::to_vec(&active).unwrap(),0o600).unwrap();
        assert!(managed.selection().is_err());assert!(managed.stage_state("..").is_err());
        write_atomic(&managed.directory.join("active.json"),b"broken-json",0o600).unwrap();assert!(managed.selection().is_err());
    }
    #[test]
    fn failed_state_staging_preserves_working_selection_and_source() {
        let outside=tempfile::tempdir().unwrap();
        let data=tempfile::tempdir().unwrap();let managed=ManagedRuntime::new(data.path());let active=selected(&managed);
        let root=managed.state_root(&active);write_atomic(&root.join("native-state"),b"original",0o600).unwrap();
        noli_platform::fs::link_dir(outside.path(),&root.join("escaping-state")).unwrap();
        assert!(managed.stage_state("generation-two").is_err());assert_eq!(managed.selection().unwrap().id,active.id);
        assert_eq!(std::fs::read(root.join("native-state")).unwrap(),b"original");
    }
    /// Retention keeps exactly the selected and previous generation/release:
    /// failed and superseded generations go after any preparation, other
    /// releases only after a success; links, an unreadable rollback point or
    /// a pending activation journal retain everything.
    #[cfg(unix)]
    #[test]
    fn retention_keeps_only_the_selected_and_previous_pair() {
        let data=tempfile::tempdir().unwrap();let outside=tempfile::tempdir().unwrap();
        let managed=ManagedRuntime::new(data.path());let previous=selected(&managed);
        let bytes=b"second verified artifact";
        let binary=BinaryRelease { version:"18.7.0".into(),asset:platform_asset().unwrap(),sha256:hex(&Sha256::digest(bytes)) };
        create_private_dir(managed.binary_path(&binary).parent().unwrap()).unwrap();write_atomic(&managed.binary_path(&binary),bytes,0o700).unwrap();
        let active=Selection { id:"generation-two".into(),state_generation:"generation-two".into(),binary,previous:Some(previous.id.clone()),..previous.clone() };
        create_private_dir(&managed.state_root(&active)).unwrap();managed.publish(&active).unwrap();
        let (generations,releases)=(managed.directory.join("generations"),managed.directory.join("releases"));
        for stale in ["superseded","failed-candidate"] { create_private_dir(&generations.join(stale).join("root")).unwrap(); }
        create_private_dir(&releases.join("18.5.0-stale")).unwrap();
        std::os::unix::fs::symlink(outside.path(),generations.join("linked")).unwrap();
        write_atomic(&outside.path().join("keep"),b"outside",0o600).unwrap();
        write_atomic(&managed.directory.join("activation.json"),b"{\"pending\":true}",0o600).unwrap();
        assert_eq!(managed.prune_retained(true).unwrap(),0);assert!(generations.join("superseded").is_dir());
        std::fs::remove_file(managed.directory.join("activation.json")).unwrap();create_private_dir(&managed.directory.join("activation.json")).unwrap();
        assert_eq!(managed.prune_retained(true).unwrap(),0);assert!(generations.join("superseded").is_dir());
        std::fs::remove_dir(managed.directory.join("activation.json")).unwrap();
        write_atomic(&managed.directory.join("activation.json"),b"null",0o600).unwrap();
        let rollback=managed.directory.join("selections/generation-one.json");let saved=std::fs::read(&rollback).unwrap();
        std::fs::remove_file(&rollback).unwrap();
        assert!(managed.prune_retained(true).is_err());assert!(generations.join("superseded").is_dir());
        write_atomic(&rollback,&saved,0o600).unwrap();
        assert_eq!(managed.prune_retained(false).unwrap(),2);
        assert!(!generations.join("superseded").exists()&&!generations.join("failed-candidate").exists());
        assert!(releases.join("18.5.0-stale").is_dir());
        assert_eq!(managed.prune_retained(true).unwrap(),1);assert!(!releases.join("18.5.0-stale").exists());
        for selection in [&active,&previous] { assert!(managed.state_root(selection).is_dir());assert!(managed.binary_path(&selection.binary).is_file()); }
        assert!(generations.join("linked").is_symlink());assert_eq!(std::fs::read(outside.path().join("keep")).unwrap(),b"outside");
        assert_eq!(managed.selection().unwrap().id,active.id);
        create_private_dir(&outside.path().join("child")).unwrap();let linked_root=data.path().join("linked-root");
        std::os::unix::fs::symlink(outside.path(),&linked_root).unwrap();
        assert_eq!(remove_unretained(&linked_root,|_| false),0);assert!(outside.path().join("child").is_dir());
    }
    #[tokio::test]
    async fn cancellation_while_native_owner_is_active_keeps_previous_state() {
        let data=tempfile::tempdir().unwrap();let managed=ManagedRuntime::new(data.path());let active=selected(&managed);
        write_atomic(&managed.state_root(&active).join("native.pid"),std::process::id().to_string().as_bytes(),0o600).unwrap();
        let cancel=CancellationToken::new();cancel.cancel();
        assert!(wait_shared_services(&managed.state_root(&active),&cancel).await.is_err());
        assert_eq!(managed.selection().unwrap().id,active.id);
    }
    #[cfg(unix)]
    #[tokio::test]
    async fn rejected_native_readiness_never_changes_selection() {
        let data=tempfile::tempdir().unwrap();let managed=ManagedRuntime::new(data.path());let active=selected(&managed);
        let script=data.path().join("bad-rpc");fixture_script(&script,b"#!/bin/sh\nprintf '%s\\n' '{\"type\":\"ready\",\"supportedProtocolVersions\":[1]}'\n");
        let launcher:Arc<dyn Launcher>=Arc::new(noli_adapter_omp::LocalLauncher { binary:Some(script),path:None });
        assert_eq!(readiness(&launcher,data.path(),data.path(),None).await.unwrap_err(), "Candidate OMP lacks native RPC protocol 2");
        assert_eq!(managed.selection().unwrap().id,active.id);
    }
    /// Windows: `bin\bun.exe` is the verified executable itself (a hard
    /// link), found on PATH without a shell; a stale command is replaced and
    /// a current one left alone.
    #[cfg(windows)]
    #[test]
    fn cached_selection_links_bun_exe_to_the_verified_binary() {
        use noli_platform::fs::FileId;
        let data = tempfile::tempdir().unwrap();
        let managed = ManagedRuntime::new(data.path());
        let active = selected(&managed);
        let binary = managed.binary_path(&active.binary);
        assert_eq!(binary.file_name().unwrap(), "omp.exe");
        let bun = binary.parent().unwrap().join("bin").join("bun.exe");
        create_private_dir(bun.parent().unwrap()).unwrap();
        std::fs::write(&bun, b"stale command").unwrap();
        assert_eq!(managed.selection().unwrap().id, active.id);
        assert_eq!(FileId::of_path(&bun).unwrap(), FileId::of_path(&binary).unwrap());
        assert_eq!(std::fs::read(&bun).unwrap(), std::fs::read(&binary).unwrap());
        prepare_bun_command(&binary, bun.parent().unwrap()).unwrap();
        assert_eq!(FileId::of_path(&bun).unwrap(), FileId::of_path(&binary).unwrap());
        let leftovers: Vec<_> = std::fs::read_dir(bun.parent().unwrap()).unwrap().map(|entry| entry.unwrap().file_name()).collect();
        assert_eq!(leftovers, ["bun.exe"]);
    }

}

/// Directory links are symbolic links on Unix and junctions on Windows, as
/// OMP's plugin manager makes them; file links, Chromium's singleton links
/// and sockets are Unix only.
#[cfg(test)]
mod bridge_link_tests {
    use super::*;
    #[cfg(unix)]
    use std::os::unix::fs::symlink;
    use noli_platform::fs::link_dir;
    /// Removes a directory link itself, never its target.
    fn unlink(link: &Path) {
        #[cfg(unix)]
        std::fs::remove_file(link).unwrap();
        #[cfg(windows)]
        std::fs::remove_dir(link).unwrap();
    }
    fn fixture()->(tempfile::TempDir,ManagedRuntime,PathBuf,PathBuf) {
        let data=tempfile::tempdir().unwrap();seed_fixture(data.path());
        let managed=ManagedRuntime::new(data.path());let selected=managed.selection().unwrap();let root=managed.state_root(&selected);
        let release=crate::bridge_updates::Active { version:selected.bridge_version,commit:selected.bridge_commit }.directory(data.path()).unwrap();
        create_private_dir(&release).unwrap();
        let link=root.join("profiles").join(ManagedRuntime::native_profile("default")).join("plugins/node_modules/omp-noli");
        create_private_dir(link.parent().unwrap()).unwrap();link_dir(&release,&link).unwrap();
        (data,managed,root,link)
    }
    #[tokio::test]
    async fn selected_bridge_link_does_not_block_quiescence_or_copy() {
        let (_data,managed,root,link)=fixture();
        assert!(selected_bridge_link(&link).unwrap());
        assert!(wait_shared_services(&root,&CancellationToken::new()).await.is_ok());
        let candidate=managed.stage_state("next-generation").unwrap();
        assert!(std::fs::symlink_metadata(candidate.join(link.strip_prefix(&root).unwrap())).is_err());
        rewrite_owned_references(&candidate,&root,&candidate).unwrap();
    }
    /// Agent-written `local://` files under a session are copied, never
    /// parsed as native entries; corrupt native state still fails, named.
    #[test]
    fn session_local_artifacts_are_not_migrated_but_corrupt_logs_are_named() {
        let (_data,managed,_root,_link)=fixture();
        let candidate=managed.stage_state("artifact-generation").unwrap();
        let session=candidate.join("profiles").join(ManagedRuntime::native_profile("default")).join("agent/sessions/-project/2026-11-18_abc");
        create_private_dir(&session.join("local")).unwrap();
        let note=b"{\"sessionFile\":\"/old/x\"}\nqualification passed\n";
        write_atomic(&session.join("local/notes.jsonl"),note,0o600).unwrap();
        rewrite_owned_references(&candidate,Path::new("/old"),&candidate).unwrap();
        assert_eq!(std::fs::read(session.join("local/notes.jsonl")).unwrap(),note);
        write_atomic(&session.join("Child.jsonl"),b"not json\n",0o600).unwrap();
        let error=rewrite_owned_references(&candidate,Path::new("/old"),&candidate).unwrap_err();
        let named=Path::new("2026-11-18_abc").join("Child.jsonl").display().to_string();
        assert!(error.starts_with("Corrupt native session entry") && error.ends_with(&named),"{error}");
    }
    #[tokio::test]
    async fn arbitrary_bridge_link_target_is_rejected_not_followed() {
        let (data,managed,root,link)=fixture();
        // This removes only the link created by this fixture, never its target.
        unlink(&link);link_dir(data.path(),&link).unwrap();
        assert!(!selected_bridge_link(&link).unwrap());
        assert!(wait_shared_services(&root,&CancellationToken::new()).await.is_err());
        assert!(managed.stage_state("next-generation").is_err());
    }
    #[test]
    fn arbitrary_profile_link_name_is_rejected() {
        let (_data,managed,root,link)=fixture();
        let other=link.parent().unwrap().join("another-plugin");link_dir(&std::fs::read_link(&link).unwrap(),&other).unwrap();
        assert!(!selected_bridge_link(&other).unwrap());
        assert!(managed.stage_state("next-generation").is_err());
        assert!(root.exists());
    }
    /// A package's relative directory link is restaged pointing into the new
    /// generation: on Windows a junction holds an absolute path, so the copy
    /// gets the candidate's own. One escaping the package store is refused.
    #[tokio::test]
    async fn relative_package_directory_link_is_restaged_into_the_candidate() {
        let (_data,managed,root,bridge)=fixture();
        let packages=bridge.parent().unwrap();
        create_private_dir(&packages.join("example")).unwrap();
        write_atomic(&packages.join("example/index.js"),b"module",0o600).unwrap();
        let alias=packages.join("alias");
        link_dir(Path::new("example"),&alias).unwrap();
        assert!(wait_shared_services(&root,&CancellationToken::new()).await.is_ok());
        let candidate=managed.stage_state("package-next-generation").unwrap();
        let staged=candidate.join(alias.strip_prefix(&root).unwrap());
        assert!(std::fs::symlink_metadata(&staged).unwrap().file_type().is_symlink());
        assert!(std::fs::canonicalize(&staged).unwrap().starts_with(std::fs::canonicalize(&candidate).unwrap()));
        assert_eq!(std::fs::read(staged.join("index.js")).unwrap(),b"module");
        unlink(&alias);
        link_dir(root.parent().unwrap(),&alias).unwrap();
        assert!(wait_shared_services(&root,&CancellationToken::new()).await.is_err());
        assert!(managed.stage_state("escaping-package-generation").is_err());
    }
    #[cfg(unix)]
    #[tokio::test]
    async fn relative_package_bin_link_survives_staging_without_service_traversal() {
        let (_data,managed,root,bridge)=fixture();
        let packages=bridge.parent().unwrap();
        let executable=packages.join("example/bin/cli.js");
        create_private_dir(executable.parent().unwrap()).unwrap();
        write_atomic(&executable,std::process::id().to_string().as_bytes(),0o700).unwrap();
        create_private_dir(&packages.join(".bin")).unwrap();
        let bin=packages.join(".bin/example");
        symlink("../example/bin/cli.js",&bin).unwrap();
        // A PID-shaped alias must not be read as service state through its link.
        symlink("../example/bin/cli.js",packages.join(".bin/example.pid")).unwrap();
        let cancel=CancellationToken::new();cancel.cancel();
        assert!(wait_shared_services(&root,&cancel).await.is_ok());
        let candidate=managed.stage_state("package-next-generation").unwrap();
        let staged=candidate.join(bin.strip_prefix(&root).unwrap());
        assert_eq!(std::fs::read_link(&staged).unwrap(),Path::new("../example/bin/cli.js"));
        assert!(std::fs::canonicalize(&staged).unwrap().starts_with(std::fs::canonicalize(&candidate).unwrap()));
        assert_eq!(std::fs::read(&staged).unwrap(),std::fs::read(&executable).unwrap());
        assert_eq!(std::fs::read_link(&bin).unwrap(),Path::new("../example/bin/cli.js"));
    }
    #[cfg(unix)]
    #[tokio::test]
    async fn disposable_native_links_do_not_block_activation_or_enter_candidate() {
        let (data,managed,root,bridge)=fixture();
        let cache=root.join("bun/cache/example/1.0.0@@@1");
        create_private_dir(cache.parent().unwrap()).unwrap();
        let cached=root.join("bun/cache/example@1.0.0@@@1");
        create_private_dir(&cached).unwrap();symlink(&cached,&cache).unwrap();
        let tracked=root.join("xdg/state/mise/tracked-configs/config");
        create_private_dir(tracked.parent().unwrap()).unwrap();symlink(data.path().join("external-config"),&tracked).unwrap();
        let run=bridge.parent().unwrap().parent().unwrap().parent().unwrap().join("run");
        create_private_dir(&run).unwrap();symlink("host-12345",run.join("SingletonLock")).unwrap();
        symlink("/tmp/nonexistent-chromium-socket",run.join("SingletonSocket")).unwrap();
        let browser=bridge.parent().unwrap().parent().unwrap().parent().unwrap().join("puppeteer/chrome/Chrome.app/Contents/Frameworks/Chrome.framework");
        create_private_dir(&browser.join("Versions/150/Resources")).unwrap();
        symlink("150",browser.join("Versions/Current")).unwrap();
        symlink("Versions/Current/Resources",browser.join("Resources")).unwrap();
        wait_shared_services(&root,&CancellationToken::new()).await.unwrap();
        let candidate=managed.stage_state("disposable-next-generation").unwrap();
        for path in [&cache,&tracked,&run,&browser] {
            assert!(std::fs::symlink_metadata(candidate.join(path.strip_prefix(&root).unwrap())).is_err());
            assert!(std::fs::symlink_metadata(path).is_ok());
        }
        write_atomic(&run.join("worker.pid"),std::process::id().to_string().as_bytes(),0o600).unwrap();
        let cancel=CancellationToken::new();cancel.cancel();
        assert!(wait_shared_services(&root,&cancel).await.unwrap_err().contains("native shared work remained active"));
    }
    #[cfg(unix)]
    #[tokio::test]
    async fn browser_profile_singletons_are_omitted_without_losing_persistent_data() {
        let (_data,managed,root,bridge)=fixture();
        let profile=bridge.parent().unwrap().parent().unwrap().parent().unwrap().join("browser-profiles/chromium-example");
        create_private_dir(&profile.join("Default")).unwrap();
        write_atomic(&profile.join("Default/Preferences"),b"saved browser preferences",0o600).unwrap();
        // A reaped child supplies a definitely stale owner PID.
        let mut child=std::process::Command::new("sh").args(["-c","exit 0"]).spawn().unwrap();
        let pid=child.id();child.wait().unwrap();
        symlink(format!("host-with-hyphens-{pid}"),profile.join("SingletonLock")).unwrap();
        symlink("9974347893874593613",profile.join("SingletonCookie")).unwrap();
        symlink("/tmp/nonexistent-chromium/SingletonSocket",profile.join("SingletonSocket")).unwrap();
        wait_shared_services(&root,&CancellationToken::new()).await.unwrap();
        let candidate=managed.stage_state("browser-next-generation").unwrap();
        let staged=candidate.join(profile.strip_prefix(&root).unwrap());
        assert_eq!(std::fs::read(staged.join("Default/Preferences")).unwrap(),b"saved browser preferences");
        for name in ["SingletonLock","SingletonCookie","SingletonSocket"] {
            assert!(std::fs::symlink_metadata(staged.join(name)).is_err());
            assert!(std::fs::symlink_metadata(profile.join(name)).unwrap().file_type().is_symlink());
        }
        symlink("/tmp",profile.join("unexpected-link")).unwrap();
        assert!(wait_shared_services(&root,&CancellationToken::new()).await.is_err());
        assert!(managed.stage_state("unsafe-browser-generation").is_err());
    }
    #[cfg(unix)]
    #[tokio::test]
    async fn browser_profile_live_or_unreadable_owner_blocks_activation() {
        for owner in [format!("host-{}",std::process::id()),"malformed".into(),"host-0".into()] {
            let (_data,_managed,root,bridge)=fixture();
            let profile=bridge.parent().unwrap().parent().unwrap().parent().unwrap().join("browser-profiles/chromium-example");
            create_private_dir(&profile).unwrap();
            symlink(owner,profile.join("SingletonLock")).unwrap();
            let cancel=CancellationToken::new();cancel.cancel();
            let error=wait_shared_services(&root,&cancel).await.unwrap_err();
            assert!(error.contains("native shared work remained active") || error.contains("browser owner"),"{error}");
        }
    }
    #[cfg(unix)]
    #[tokio::test]
    async fn singleton_names_outside_browser_profiles_remain_unsafe() {
        let (_data,managed,root,_bridge)=fixture();
        symlink("host-123",root.join("SingletonLock")).unwrap();
        assert!(wait_shared_services(&root,&CancellationToken::new()).await.is_err());
        assert!(managed.stage_state("unsafe-singleton-generation").is_err());
    }
    #[cfg(unix)]
    #[tokio::test]
    async fn disposable_runtime_socket_still_blocks_activation() {
        // macOS TMPDIR plus the full managed fixture exceeds sockaddr_un.
        let data=tempfile::Builder::new().prefix("noli-").tempdir_in("/tmp").unwrap();
        let root=data.path().join("generations/g/root");
        let run=root.join("xdg/run");create_private_dir(&run).unwrap();
        let _listener=std::os::unix::net::UnixListener::bind(run.join("service.sock")).unwrap();
        let cancel=CancellationToken::new();cancel.cancel();
        assert!(wait_shared_services(&root,&cancel).await.unwrap_err().contains("native shared work remained active"));
    }
    #[cfg(unix)]
    #[tokio::test]
    async fn unsafe_package_links_reject_quiescence_and_staging() {
        for kind in ["absolute", "external", "root-escape", "foreign-state", "bridge-escape", "broken"] {
            let (data,managed,root,bridge)=fixture();
            let packages=bridge.parent().unwrap();
            create_private_dir(&packages.join(".bin")).unwrap();
            write_atomic(&packages.join("local.js"),b"local",0o600).unwrap();
            write_atomic(&root.join("foreign.js"),b"foreign",0o600).unwrap();
            write_atomic(&data.path().join("external.js"),b"external",0o600).unwrap();
            write_atomic(&root.parent().unwrap().join("outside.js"),b"outside",0o600).unwrap();
            let target=match kind {
                "absolute"=>packages.join("local.js"),
                "external"=>PathBuf::from("../../../../../../../../../external.js"),
                "root-escape"=>PathBuf::from("../../../../../../outside.js"),
                "foreign-state"=>PathBuf::from("../../../../../foreign.js"),
                "bridge-escape"=>PathBuf::from("../omp-noli"),
                _=>PathBuf::from("../missing.js"),
            };
            symlink(&target,packages.join(".bin/unsafe")).unwrap();
            assert!(wait_shared_services(&root,&CancellationToken::new()).await.is_err(),"{kind}");
            assert!(managed.stage_state("unsafe-package-generation").is_err(),"{kind}");
            assert_eq!(std::fs::read(root.join("foreign.js")).unwrap(),b"foreign");
        }
    }
    /// OMP's JS eval tool installs packages per environment under the agent
    /// cache, with the usual relative `.bin` links (#360). They neither block
    /// activation nor are dropped: the candidate keeps the same relative link.
    #[cfg(unix)]
    #[tokio::test]
    async fn eval_js_package_links_pass_quiescence_and_survive_staging() {
        let (_data,managed,root,_bridge)=fixture();
        let environment=root.join("profiles").join(ManagedRuntime::native_profile("default")).join("agent/cache/eval-js/environments/5445fe559c0929b5/node_modules");
        let executable=environment.join("acorn/bin/acorn");
        create_private_dir(executable.parent().unwrap()).unwrap();
        write_atomic(&executable,b"#!/usr/bin/env node",0o700).unwrap();
        create_private_dir(&environment.join(".bin")).unwrap();
        let bin=environment.join(".bin/acorn");
        symlink("../acorn/bin/acorn",&bin).unwrap();
        let cancel=CancellationToken::new();cancel.cancel();
        assert!(wait_shared_services(&root,&cancel).await.is_ok());
        let candidate=managed.stage_state("eval-js-next-generation").unwrap();
        let staged=candidate.join(bin.strip_prefix(&root).unwrap());
        assert_eq!(std::fs::read_link(&staged).unwrap(),Path::new("../acorn/bin/acorn"));
        assert!(std::fs::canonicalize(&staged).unwrap().starts_with(std::fs::canonicalize(&candidate).unwrap()));
        assert_eq!(std::fs::read(&staged).unwrap(),b"#!/usr/bin/env node");
    }
    /// An eval-js link stays inside its own environment: one reaching another
    /// environment, the plugin store or outside, absolute, or outside any
    /// `node_modules` is refused, and the error names it from the state root.
    #[cfg(unix)]
    #[tokio::test]
    async fn unsafe_eval_js_links_are_refused_with_their_state_path() {
        for (kind, link, target, reason) in [
            ("other-environment", "environments/a/node_modules/.bin/unsafe", "../../../b/node_modules/tool.js", "an escaping link"),
            ("plugin-store", "environments/a/node_modules/.bin/unsafe", "../../../../../../../plugins/node_modules/local.js", "an escaping link"),
            ("absolute", "environments/a/node_modules/.bin/unsafe", "/usr/bin/env", "an absolute link"),
            ("outside-node-modules", "environments/a/unsafe", "node_modules/tool.js", "an unsafe link"),
        ] {
            let (_data,managed,root,bridge)=fixture();
            write_atomic(&bridge.parent().unwrap().join("local.js"),b"local",0o600).unwrap();
            let profile=root.join("profiles").join(ManagedRuntime::native_profile("default"));
            let eval=profile.join("agent/cache/eval-js");
            for environment in ["a","b"] {
                create_private_dir(&eval.join("environments").join(environment).join("node_modules/.bin")).unwrap();
                write_atomic(&eval.join("environments").join(environment).join("node_modules/tool.js"),b"tool",0o600).unwrap();
            }
            let link=eval.join(link);
            symlink(target,&link).unwrap();
            let named=link.strip_prefix(&root).unwrap().display().to_string();
            let error=wait_shared_services(&root,&CancellationToken::new()).await.unwrap_err();
            assert!(error.contains(reason) && error.ends_with(&named),"{kind}: {error}");
            let error=managed.stage_state("unsafe-eval-js-generation").unwrap_err();
            assert!(error.contains(reason) && error.ends_with(&named),"{kind}: {error}");
        }
    }
    /// A refused copy leaves no partial generation behind: each retry would
    /// otherwise strand another copy of the state.
    #[cfg(unix)]
    #[test]
    fn failed_staging_removes_only_the_generation_it_created() {
        let (_data,managed,root,_bridge)=fixture();
        let bin=root.join("profiles").join(ManagedRuntime::native_profile("default")).join("agent/cache/eval-js/environments/a/node_modules/.bin");
        create_private_dir(&bin).unwrap();
        symlink("/usr/bin/env",bin.join("unsafe")).unwrap();
        let generations=managed.directory.join("generations");
        assert!(managed.stage_state("refused-generation").is_err());
        assert!(!generations.join("refused-generation").exists());
        create_private_dir(&generations.join("existing-generation/root")).unwrap();
        assert!(managed.stage_state("existing-generation").is_err());
        assert!(generations.join("existing-generation/root").is_dir());
        assert!(root.is_dir());
    }
}
