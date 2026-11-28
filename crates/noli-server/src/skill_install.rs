//! Bounded target-machine skill transfers. All filesystem/archive work runs on blocking workers.
use std::{collections::HashSet, fs, io::{Read, Write}, net::{IpAddr, SocketAddr}, path::{Component, Path, PathBuf}, time::{Duration, SystemTime}};
use base64::{Engine, engine::general_purpose::STANDARD};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};

const TOTAL: u64 = 64 * 1024 * 1024;
const FILE: u64 = 16 * 1024 * 1024;
const UPLOAD: u64 = TOTAL + 10000 * 1024 + 1024;
const CHUNK: usize = 196608;
const ENTRIES: usize = 10000;
const TTL: Duration = Duration::from_secs(3600);
const STAGES: usize = 8;
const RATIO: u64 = 200;

#[derive(Serialize, Deserialize)]
struct Metadata { id: String, filename: String, size: u64, sha256: String, received: u64 }

async fn blocking<T: Send + 'static>(f: impl FnOnce() -> Result<T, String> + Send + 'static) -> Result<T, String> {
    tokio::task::spawn_blocking(f).await.map_err(|_| "Skill transfer worker failed".to_owned())?
}
fn digest(bytes: &[u8]) -> String { format!("{:x}", Sha256::digest(bytes)) }
fn hash_valid(s: &str) -> bool { s.len() == 64 && s.bytes().all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b)) }
fn io(e: impl std::fmt::Display) -> String { format!("Skill transfer: {e}") }
fn stage_root(root: &Path) -> PathBuf { root.join("skill-uploads") }
fn stage(root: &Path, id: &str) -> Result<PathBuf, String> {
    let id = uuid::Uuid::parse_str(id).map_err(|_| "Invalid skill upload identity")?;
    Ok(stage_root(root).join((usize::from(id.as_bytes()[0]) % STAGES).to_string()))
}
fn cleanup(root: &Path) -> Result<(), String> {
    crate::paths::create_private_dir(root).map_err(io)?;
    let mut count = 0;
    for entry in fs::read_dir(root).map_err(io)? {
        let entry = entry.map_err(io)?;
        if !entry.file_type().map_err(io)?.is_dir() { continue; }
        let age = SystemTime::now().duration_since(entry.metadata().map_err(io)?.modified().map_err(io)?).unwrap_or_default();
        if age > TTL { fs::remove_dir_all(entry.path()).map_err(io)?; } else { count += 1; }
    }
    if count >= STAGES { return Err("Too many unfinished skill uploads; finish an upload or wait for expiry".into()); }
    Ok(())
}
pub(crate) async fn begin(root: &Path, filename: String, size: u64, sha256: String) -> Result<Value, String> {
    let root = root.to_owned();
    blocking(move || {
        format_kind(&filename)?;
        if size == 0 || size > UPLOAD || !hash_valid(&sha256) { return Err("Invalid skill upload size or SHA256".into()); }
        let uploads = stage_root(&root); cleanup(&uploads)?;
        // Eight atomically claimed directories bound disk usage even when
        // separate workflow instances begin transfers concurrently. No gate
        // is held over hashing, extraction, network or filesystem durability.
        let mut claimed = None;
        let seed = uuid::Uuid::new_v4();
        for slot in 0..STAGES {
            let mut identity = *seed.as_bytes(); identity[0] = slot as u8;
            let id = uuid::Uuid::from_bytes(identity).to_string();
            let dir = stage(&root, &id)?;
            match fs::create_dir(&dir) {
                Ok(()) => { claimed = Some((id, dir)); break; },
                Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => continue,
                Err(error) => return Err(io(error)),
            }
        }
        let (id, dir) = claimed.ok_or("Too many unfinished skill uploads")?;
        #[cfg(unix)] { use std::os::unix::fs::PermissionsExt; fs::set_permissions(&dir, fs::Permissions::from_mode(0o700)).map_err(io)?; }
        let result = (|| { crate::paths::write_atomic(&dir.join("metadata.json"), &serde_json::to_vec(&Metadata { id: id.clone(), filename, size, sha256, received: 0 }).map_err(io)?, 0o600).map_err(io)?; noli_platform::fs::open_options().write(true).create_new(true).open(dir.join("bytes")).map_err(io)?; Ok(json!({"upload_id":id,"chunk_size":CHUNK})) })();
        if result.is_err() { let _ = fs::remove_dir_all(dir); } result
    }).await
}
/// The upload's exclusive lock, released explicitly: a process spawned
/// concurrently can inherit the descriptor until it execs, and that copy
/// would keep the lock held after this handle closes ("Upload is busy").
struct UploadLock(fs::File);
impl Drop for UploadLock {
    fn drop(&mut self) { let _ = fs2::FileExt::unlock(&self.0); }
}
fn lock_upload(dir: &Path) -> Result<UploadLock, String> {
    let file = noli_platform::fs::open_options().read(true).write(true).open(dir.join("bytes")).map_err(io)?;
    fs2::FileExt::try_lock_exclusive(&file).map_err(|_| "Upload is busy".to_owned())?;
    Ok(UploadLock(file))
}
pub(crate) async fn chunk(root: &Path, id: String, offset: u64, content: String, sha256: String) -> Result<Value, String> {
    let root = root.to_owned();
    blocking(move || {
        if content.len() > CHUNK.div_ceil(3) * 4 || !hash_valid(&sha256) { return Err("Invalid upload chunk".into()); }
        let bytes = STANDARD.decode(content).map_err(io)?;
        if bytes.is_empty() || bytes.len() > CHUNK || digest(&bytes) != sha256 { return Err("Upload chunk SHA256 mismatch".into()); }
        let dir = stage(&root, &id)?;
        let lock = lock_upload(&dir)?;
        let mut meta: Metadata = serde_json::from_slice(&noli_platform::fs::read(dir.join("metadata.json")).map_err(io)?).map_err(io)?;
        if meta.id != id { return Err("Skill upload has expired".into()); }
        if offset != meta.received || offset + bytes.len() as u64 > meta.size { return Err("Unexpected upload offset".into()); }
        // Metadata is authoritative; truncate bytes left by an interrupted previous append.
        lock.0.set_len(offset).map_err(io)?;
        let mut writer = &lock.0; use std::io::{Seek, SeekFrom}; writer.seek(SeekFrom::Start(offset)).map_err(io)?;
        writer.write_all(&bytes).map_err(io)?; writer.sync_data().map_err(io)?;
        meta.received += bytes.len() as u64;
        crate::paths::write_atomic(&dir.join("metadata.json"), &serde_json::to_vec(&meta).map_err(io)?, 0o600).map_err(io)?;
        Ok(json!({"received":meta.received}))
    }).await
}
/// Keep this guard alive until the existing atomic folder installer has copied `path`.
pub(crate) struct PreparedSkill { directory: Option<tempfile::TempDir>, pub(crate) path: PathBuf }
impl Drop for PreparedSkill {
    fn drop(&mut self) {
        if let Some(directory) = self.directory.take() {
            // Cancellation drops this guard too; recursive deletion must never
            // run on the async caller, even when installation exits early.
            if let Ok(runtime) = tokio::runtime::Handle::try_current() {
                runtime.spawn_blocking(move || drop(directory));
            } else { drop(directory); }
        }
    }
}
/// Admission checks only the completed stage metadata. The ordered effect
/// rechecks the full SHA-256 and performs extraction off the reply path.
pub(crate) async fn validate_staged(root: &Path, id: String) -> Result<(), String> {
    let root = root.to_owned();
    blocking(move || {
        let dir = stage(&root, &id)?;
        let metadata = fs::symlink_metadata(dir.join("metadata.json")).map_err(io)?;
        if !metadata.is_file() || metadata.len() > 4096 { return Err("Invalid skill upload metadata".into()); }
        let meta: Metadata = serde_json::from_slice(&noli_platform::fs::read(dir.join("metadata.json")).map_err(io)?).map_err(io)?;
        let bytes = fs::symlink_metadata(dir.join("bytes")).map_err(io)?;
        if meta.id != id || meta.size == 0 || meta.size > UPLOAD || meta.received != meta.size || !hash_valid(&meta.sha256) || !bytes.is_file() || bytes.len() != meta.size { return Err("Skill upload is incomplete or expired".into()); }
        Ok(())
    }).await
}
pub(crate) async fn finish(root: &Path, id: String) -> Result<PreparedSkill, String> {
    let root = root.to_owned();
    blocking(move || {
        let dir = stage(&root, &id)?;
        let lock = lock_upload(&dir)?;
        let meta: Metadata = serde_json::from_slice(&noli_platform::fs::read(dir.join("metadata.json")).map_err(io)?).map_err(io)?;
        if meta.id != id { return Err("Skill upload has expired".into()); }
        let result = (|| {
            if meta.received != meta.size { return Err("Skill upload is incomplete".into()); }
            let mut bytes = Vec::new(); (&lock.0).take(UPLOAD + 1).read_to_end(&mut bytes).map_err(io)?;
            if bytes.len() as u64 != meta.size || digest(&bytes) != meta.sha256 { return Err("Skill upload SHA256 mismatch".into()); }
            prepare(&meta.filename, &bytes)
        })();
        drop(lock);
        let _ = fs::remove_dir_all(dir); result
    }).await
}
#[derive(Clone, Copy)]
enum Format { Markdown, Zip, Tar, Gzip }
fn format_kind(name: &str) -> Result<Format, String> {
    if name.len() > 512 { return Err("Skill filename is too long".into()); }
    let name = name.to_ascii_lowercase();
    if name == "skill.md" { Ok(Format::Markdown) } else if name.ends_with(".zip") { Ok(Format::Zip) } else if name.ends_with(".tar.gz") || name.ends_with(".tgz") { Ok(Format::Gzip) } else if name.ends_with(".tar") { Ok(Format::Tar) } else { Err("Choose SKILL.md, .zip, .tar, .tar.gz or .tgz".into()) }
}
/// The archive type the content itself declares: forge and CDN download URLs
/// often end without an extension. Markdown has no signature.
fn sniff(bytes: &[u8]) -> Option<Format> {
    if bytes.starts_with(b"PK\x03\x04") || bytes.starts_with(b"PK\x05\x06") { Some(Format::Zip) }
    else if bytes.starts_with(&[0x1f, 0x8b]) { Some(Format::Gzip) }
    else if bytes.get(257..262) == Some(b"ustar".as_slice()) { Some(Format::Tar) }
    else { None }
}
/// The type a `Content-Disposition` filename names, if any.
fn disposition_kind(value: &str) -> Option<Format> {
    value.split(';').filter_map(|part| part.trim().split_once('=')).find_map(|(key, name)| {
        // RFC 6266 `filename*` is `charset'language'value`; dots are never encoded.
        let name = match key.trim().to_ascii_lowercase().as_str() { "filename*" => name.rsplit('\'').next()?, "filename" => name.trim().trim_matches('"'), _ => return None };
        format_kind(name.rsplit(['/', '\\']).next()?).ok()
    })
}
fn relative(name: &str) -> Result<PathBuf, String> {
    if name.is_empty() || name.contains('\\') || name.contains(':') || name.chars().any(char::is_control) || name.split('/').any(|part| matches!(part, "" | "." | "..")) { return Err("Unsafe skill archive path".into()); }
    let path = Path::new(name);
    if path.components().count() > 24 || path.components().any(|c| !matches!(c, Component::Normal(_))) { return Err("Unsafe skill archive path".into()); }
    Ok(path.to_owned())
}
struct Extraction { root: PathBuf, names: HashSet<PathBuf>, count: usize, total: u64, compressed: u64 }
impl Extraction {
    fn entry(&mut self, name: &str, directory: bool, size: u64, mut reader: impl Read) -> Result<(), String> {
        let name = name.trim_end_matches('/'); let path = relative(name)?;
        self.count += 1;
        if self.count > ENTRIES || !self.names.insert(path.clone()) || size > FILE { return Err("Skill archive entry limit or duplicate path".into()); }
        self.total = self.total.checked_add(size).ok_or("Skill archive size overflow")?;
        if self.total > TOTAL || self.total > self.compressed.saturating_mul(RATIO) { return Err("Skill archive expansion limit".into()); }
        let target = self.root.join(path);
        if directory { if size != 0 { return Err("Invalid archive directory".into()); } fs::create_dir_all(target).map_err(io)?; return Ok(()); }
        fs::create_dir_all(target.parent().ok_or("Invalid skill path")?).map_err(io)?;
        let mut file = noli_platform::fs::open_options().write(true).create_new(true).open(target).map_err(io)?;
        let copied = std::io::copy(&mut reader.by_ref().take(size + 1), &mut file).map_err(io)?;
        if copied != size { return Err("Invalid skill archive entry size".into()); } Ok(())
    }
}
impl Extraction {
    /// Ignored entries still count toward the entry cap; they are never written.
    fn skip(&mut self) -> Result<(), String> {
        self.count += 1;
        if self.count > ENTRIES { return Err("Skill archive entry limit or duplicate path".into()); }
        Ok(())
    }
}
/// macOS Finder adds resource forks under `__MACOSX/` and `.DS_Store` files.
fn ignored(name: &str) -> bool {
    let name = name.trim_end_matches('/');
    name == "__MACOSX" || name.starts_with("__MACOSX/") || name.rsplit('/').next() == Some(".DS_Store")
}
fn executable_mode(root: &Path, name: &str, executable: bool) -> Result<(), String> {
    #[cfg(unix)]
    if executable {
        use std::os::unix::fs::PermissionsExt;
        // Preserve only execution, never archive-owned setuid/setgid or write bits.
        fs::set_permissions(root.join(relative(name.trim_end_matches('/'))?), fs::Permissions::from_mode(0o700)).map_err(io)?;
    }
    #[cfg(not(unix))]
    let _ = (root, name, executable);
    Ok(())
}
/// An upload is typed by its chosen file's name.
fn prepare(filename: &str, bytes: &[u8]) -> Result<PreparedSkill, String> { extract(format_kind(filename)?, bytes) }
fn extract(format: Format, bytes: &[u8]) -> Result<PreparedSkill, String> {
    if bytes.is_empty() || bytes.len() as u64 > UPLOAD { return Err("Skill download size limit".into()); }
    let directory = tempfile::Builder::new().prefix("noli-skill-").tempdir().map_err(io)?;
    let root = directory.path().join("content"); fs::create_dir(&root).map_err(io)?;
    let mut extraction = Extraction { root: root.clone(), names: HashSet::new(), count: 0, total: 0, compressed: bytes.len() as u64 };
    match format {
        Format::Markdown => extraction.entry("SKILL.md", false, bytes.len() as u64, bytes)?,
        Format::Zip => {
            // The ZIP reader indexes entries by name and silently replaces duplicate
            // names. Check the on-wire count before allocating its index, then
            // require an exact match so hidden duplicate entries cannot bypass
            // entry limits or validation. ZIP64's 65535 sentinel exceeds our cap.
            let footer = bytes.len().saturating_sub(65557);
            let footer = bytes[footer..].windows(4).rposition(|part| part == b"PK\x05\x06").map(|offset| footer + offset).ok_or("Missing ZIP directory")?;
            let end = bytes.get(footer..footer + 22).ok_or("Truncated ZIP directory")?;
            let count = usize::from(u16::from_le_bytes([end[10], end[11]]));
            let comment = usize::from(u16::from_le_bytes([end[20], end[21]]));
            if footer + 22 + comment != bytes.len() || end[4..8] != [0; 4] || end[8..10] != end[10..12] || count > ENTRIES { return Err("Invalid or oversized ZIP directory".into()); }
            let mut archive = zip::ZipArchive::new(std::io::Cursor::new(bytes)).map_err(io)?;
            if archive.len() != count { return Err("Duplicate skill archive path".into()); }
            for i in 0..archive.len() {
                let entry = archive.by_index(i).map_err(io)?;
                if entry.encrypted() { return Err("Encrypted skill archives are forbidden".into()); }
                let name = entry.name().map_err(io)?.into_owned();
                if ignored(&name) { extraction.skip()?; continue; }
                let mode = entry.unix_mode().unwrap_or(0) & 0o170000;
                if !matches!(mode, 0 | 0o100000 | 0o040000) { return Err("Skill archive links and devices are forbidden".into()); }
                let is_dir = entry.is_dir(); let size = entry.size();
                let executable = entry.unix_mode().is_some_and(|mode| mode & 0o111 != 0);
                extraction.entry(&name, is_dir, size, entry)?;
                executable_mode(&root, &name, !is_dir && executable)?;
            }
        }
        kind => {
            let reader: Box<dyn Read + '_> = if matches!(kind, Format::Gzip) { Box::new(flate2::read::GzDecoder::new(bytes)) } else { Box::new(bytes) };
            // Include header/padding overhead in a hard decompression budget, even for empty entries.
            let mut archive = tar::Archive::new(reader.take(TOTAL + ENTRIES as u64 * 1024 + 1));
            for entry in archive.entries().map_err(io)? {
                let entry = entry.map_err(io)?; let kind = entry.header().entry_type();
                // `git archive` (and forge tarball downloads) start with a pax
                // global header carrying the commit id; it is metadata, not a file.
                if kind == tar::EntryType::XGlobalHeader { extraction.skip()?; continue; }
                let name = std::str::from_utf8(&entry.path_bytes()).map_err(io)?.to_owned();
                if ignored(&name) { extraction.skip()?; continue; }
                if !(kind.is_file() || kind.is_dir()) { return Err("Skill archive links and special entries are forbidden".into()); }
                let size = entry.size();
                let executable = kind.is_file() && entry.header().mode().map_err(io)? & 0o111 != 0;
                extraction.entry(&name, kind.is_dir(), size, entry)?;
                executable_mode(&root, &name, executable)?;
            }
        }
    }
    let manifests: Vec<_> = extraction.names.iter().filter(|p| p.file_name().is_some_and(|n| n == "SKILL.md")).collect();
    if manifests.len() != 1 { return Err("Archive must contain exactly one SKILL.md".into()); }
    let manifest = manifests[0]; let parent = manifest.parent().ok_or("Missing skill root")?;
    if parent.components().count() > 1 || extraction.names.iter().any(|p| !parent.as_os_str().is_empty() && p != parent && !p.starts_with(parent)) { return Err("Archive must contain one top-level skill root".into()); }
    let path = root.join(parent);
    let metadata = fs::symlink_metadata(path.join("SKILL.md")).map_err(io)?;
    if !metadata.is_file() { return Err("SKILL.md must be a text file".into()); }
    let text = String::from_utf8(noli_platform::fs::read(path.join("SKILL.md")).map_err(io)?).map_err(io)?;
    // The installer names a skill from frontmatter, else its directory. A
    // root-level SKILL.md has only the private staging directory to fall back on.
    if parent.as_os_str().is_empty() && frontmatter_name(&text).is_none() {
        return Err("A SKILL.md uploaded on its own or at the archive root must declare a frontmatter name".into());
    }
    Ok(PreparedSkill { directory: Some(directory), path })
}
fn frontmatter_name(text: &str) -> Option<String> {
    let text = text.strip_prefix("---\n").or_else(|| text.strip_prefix("---\r\n"))?;
    let end = text.find("\n---")?;
    let value: serde_yaml_ng::Value = serde_yaml_ng::from_str(&text[..end]).ok()?;
    value.get("name")?.as_str().filter(|name| !name.trim().is_empty()).map(str::to_owned)
}

fn public_address(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(ip) => { let o = ip.octets(); !(ip.is_private() || ip.is_loopback() || ip.is_link_local() || ip.is_unspecified() || ip.is_multicast() || ip.is_broadcast() || o[0] == 0 || o[0] >= 240 || o[0] == 127 || (o[0] == 100 && (64..=127).contains(&o[1])) || (o[0] == 192 && o[1] == 0 && matches!(o[2], 0 | 2)) || (o[0] == 198 && (o[1] == 18 || o[1] == 19))) },
        IpAddr::V6(ip) => {
            let s = ip.segments();
            // Special-use space inside 2000::/3: Teredo 2001::/32, benchmarking
            // 2001:2::/48, ORCHID 2001:10::/28, ORCHIDv2 2001:20::/28 and
            // documentation 2001:db8::/32. The rest of 2001::/16 is public.
            let special = s[0] == 0x2001 && (s[1] == 0 || (s[1] == 2 && s[2] == 0) || matches!(s[1] & 0xfff0, 0x10 | 0x20) || s[1] == 0xdb8);
            ip.to_ipv4_mapped().map(|ip| public_address(IpAddr::V4(ip))).unwrap_or(s[0] & 0xe000 == 0x2000 && !special)
        }
    }
}
/// Exact local test servers treated as public so tests drive the real redirect loop.
#[cfg(test)]
static TEST_PUBLIC: std::sync::LazyLock<parking_lot::Mutex<HashSet<SocketAddr>>> = std::sync::LazyLock::new(Default::default);
fn allowed(address: &SocketAddr) -> bool {
    #[cfg(test)]
    if TEST_PUBLIC.lock().contains(address) { return true; }
    public_address(address.ip())
}
/// Every redirect gets a fresh validation and a client with DNS pinned to validated addresses.
#[cfg(test)]
type DownloadHold = (std::sync::Arc<tokio::sync::Notify>, std::sync::Arc<tokio::sync::Semaphore>);
#[cfg(test)]
static DOWNLOAD_HOLDS: std::sync::LazyLock<parking_lot::Mutex<std::collections::BTreeMap<String, DownloadHold>>> = std::sync::LazyLock::new(Default::default);
#[cfg(test)]
pub(crate) fn hold_download(url: String) -> DownloadHold {
    let hold = (std::sync::Arc::new(tokio::sync::Notify::new()), std::sync::Arc::new(tokio::sync::Semaphore::new(0)));
    DOWNLOAD_HOLDS.lock().insert(url, hold.clone());
    hold
}
pub(crate) async fn download(url: String) -> Result<PreparedSkill, String> {
    #[cfg(test)]
    {
        let hold = DOWNLOAD_HOLDS.lock().remove(&url);
        if let Some((entered, release)) = hold {
            entered.notify_one();
            release.acquire().await.map_err(io)?.forget();
        }
    }
    if url.len() > 4096 { return Err("Skill URL is too long".into()); }
    let mut url = reqwest::Url::parse(&url).map_err(io)?;
    // The first URL in the redirect chain that names a supported file. Forge
    // archive links redirect to extensionless download URLs.
    let mut named = None;
    for hop in 0..=5 {
        if named.is_none() { named = url.path_segments().and_then(|mut p| p.next_back()).and_then(|name| format_kind(name).ok()); }
        if !matches!(url.scheme(), "http" | "https") || !url.username().is_empty() || url.password().is_some() { return Err("Use a direct public HTTP(S) skill URL".into()); }
        let host = url.host_str().ok_or("Missing URL host")?.to_owned();
        let port = url.port_or_known_default().ok_or("Missing URL port")?;
        let addresses: Vec<SocketAddr> = tokio::time::timeout(Duration::from_secs(10), tokio::net::lookup_host((host.as_str(), port))).await.map_err(io)?.map_err(io)?.collect();
        if addresses.is_empty() || addresses.iter().any(|a| !allowed(a)) { return Err("Skill URL must resolve only to public addresses".into()); }
        let client = reqwest::Client::builder().no_proxy().redirect(reqwest::redirect::Policy::none()).connect_timeout(Duration::from_secs(10)).timeout(Duration::from_secs(60)).resolve_to_addrs(&host, &addresses).build().map_err(io)?;
        let response = client.get(url.clone()).send().await.map_err(io)?;
        if response.status().is_redirection() {
            if hop == 5 { return Err("Too many skill URL redirects".into()); }
            let location = response.headers().get(reqwest::header::LOCATION).ok_or("Redirect has no location")?.to_str().map_err(io)?;
            url = url.join(location).map_err(io)?; continue;
        }
        if !response.status().is_success() { return Err(format!("Skill URL returned HTTP {}", response.status())); }
        if response.content_length().is_some_and(|n| n > UPLOAD) { return Err("Skill download size limit".into()); }
        let disposition = response.headers().get(reqwest::header::CONTENT_DISPOSITION).and_then(|value| value.to_str().ok()).and_then(disposition_kind);
        let bytes = bounded_body(response).await?;
        let format = sniff(&bytes).or(disposition).or(named).ok_or("The skill URL must serve SKILL.md, .zip, .tar, .tar.gz or .tgz")?;
        return blocking(move || extract(format, &bytes)).await;
    }
    Err("Too many skill URL redirects".into())
}

async fn bounded_body(mut response: reqwest::Response) -> Result<Vec<u8>, String> {
    if response.content_length().is_some_and(|n| n > UPLOAD) { return Err("Skill download size limit".into()); }
    let mut bytes = Vec::new();
    while let Some(chunk) = response.chunk().await.map_err(io)? {
        if bytes.len() as u64 + chunk.len() as u64 > UPLOAD { return Err("Skill download size limit".into()); }
        bytes.extend_from_slice(&chunk);
    }
    Ok(bytes)
}

#[cfg(test)]
mod tests {
    use super::*;
    async fn local_response(headers: String) -> reqwest::Response {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        tokio::spawn(async move {
            let (mut stream, _) = listener.accept().await.unwrap();
            let mut request = [0u8; 4096]; let _ = stream.read(&mut request).await.unwrap();
            stream.write_all(headers.as_bytes()).await.unwrap();
        });
        reqwest::Client::builder().no_proxy().redirect(reqwest::redirect::Policy::none()).build().unwrap().get(format!("http://{address}/SKILL.md")).send().await.unwrap()
    }
    #[tokio::test]
    async fn local_http_size_and_redirect_guard() {
        let response = local_response(format!("HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n", UPLOAD + 1)).await;
        assert!(bounded_body(response).await.unwrap_err().contains("size limit"));
    }
    /// Serves `response` to every connection on a loopback port the download policy treats as public.
    async fn allowed_server<R: AsRef<[u8]> + Send + 'static>(response: impl Fn(SocketAddr) -> R + Send + Sync + 'static) -> SocketAddr {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        TEST_PUBLIC.lock().insert(address);
        let response = std::sync::Arc::new(response);
        tokio::spawn(async move {
            while let Ok((mut stream, _)) = listener.accept().await {
                let response = response.clone();
                tokio::spawn(async move {
                    let mut request = [0u8; 4096]; let _ = stream.read(&mut request).await;
                    let _ = stream.write_all(response(address).as_ref()).await;
                });
            }
        });
        address
    }
    fn redirect(location: &str) -> String { format!("HTTP/1.1 302 Found\r\nLocation: {location}\r\nContent-Length: 0\r\nConnection: close\r\n\r\n") }
    #[tokio::test]
    async fn download_revalidates_every_redirect_hop() {
        let body = "---\nname: redirected\ndescription: Redirect fixture\n---\nBody";
        let target = allowed_server(move |_| format!("HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}", body.len())).await;
        let hop = allowed_server(move |_| redirect(&format!("http://{target}/SKILL.md"))).await;
        let prepared = download(format!("http://{hop}/start")).await.expect("allowed redirect is followed");
        assert!(std::fs::read_to_string(prepared.path.join("SKILL.md")).unwrap().contains("name: redirected"));
        let private = allowed_server(|_| redirect("http://169.254.169.254/SKILL.md")).await;
        assert!(download(format!("http://{private}/SKILL.md")).await.err().unwrap().contains("public addresses"));
        let looping = allowed_server(|address| redirect(&format!("http://{address}/SKILL.md"))).await;
        assert!(download(format!("http://{looping}/SKILL.md")).await.err().unwrap().contains("Too many skill URL redirects"));
    }
    fn ok_response(body: &[u8], headers: &str) -> Vec<u8> {
        let mut bytes = format!("HTTP/1.1 200 OK\r\nContent-Length: {}\r\n{headers}Connection: close\r\n\r\n", body.len()).into_bytes();
        bytes.extend_from_slice(body); bytes
    }
    #[tokio::test]
    async fn download_types_extensionless_forge_archives_by_content_or_disposition() {
        // A forge archive link redirects to an extensionless download URL.
        let archive = ok_response(&gzip(&tar_fixture(&[("example-main/SKILL.md", b"---\nname: example\n---\nBody")])), "");
        let codeload = allowed_server(move |_| archive.clone()).await;
        let link = allowed_server(move |_| redirect(&format!("http://{codeload}/group/repo/tar.gz/refs/heads/main"))).await;
        let prepared = download(format!("http://{link}/group/repo/archive/refs/heads/main.tar.gz")).await.expect("a tar.gz behind an extensionless URL installs");
        assert!(prepared.path.ends_with("example-main") && prepared.path.join("SKILL.md").is_file());
        // SKILL.md has no signature: Content-Disposition names it.
        let body = b"---\nname: disposed\n---\nBody";
        let named = ok_response(body, "Content-Disposition: attachment; filename*=UTF-8''SKILL.md\r\n");
        let asset = allowed_server(move |_| named.clone()).await;
        let prepared = download(format!("http://{asset}/releases/assets/0b9c")).await.expect("Content-Disposition names the file");
        assert!(std::fs::read_to_string(prepared.path.join("SKILL.md")).unwrap().contains("name: disposed"));
        // Nothing names or signs the content.
        let unnamed = ok_response(body, "");
        let anonymous = allowed_server(move |_| unnamed.clone()).await;
        assert!(download(format!("http://{anonymous}/download")).await.err().unwrap().contains("must serve"));
        assert!(matches!(disposition_kind("attachment; filename=\"repo-main.tar.gz\""), Some(Format::Gzip)));
        assert!(disposition_kind("inline").is_none());
    }
    fn gzip(bytes: &[u8]) -> Vec<u8> {
        let mut encoder = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::default());
        encoder.write_all(bytes).unwrap(); encoder.finish().unwrap()
    }
    #[test]
    fn gzip_rejects_special_entries_and_invalid_roots() {
        for kind in [tar::EntryType::Symlink, tar::EntryType::Link, tar::EntryType::Char, tar::EntryType::Block, tar::EntryType::Fifo] {
            let mut builder = tar::Builder::new(Vec::new());
            let mut header = tar::Header::new_gnu(); header.set_entry_type(kind); header.set_size(0); header.set_mode(0o600); header.set_link_name("/etc/passwd").unwrap(); header.set_cksum();
            builder.append_data(&mut header, "SKILL.md", std::io::empty()).unwrap();
            assert!(prepare("skill.tar.gz", &gzip(&builder.into_inner().unwrap())).is_err());
        }
        for entries in [vec![("a/SKILL.md", b"a".as_slice()), ("b/file", b"b".as_slice())], vec![("SKILL.md", b"a".as_slice()), ("SKILL.md", b"b".as_slice())], vec![("a/b/SKILL.md", b"a".as_slice())]] {
            assert!(prepare("skill.tar.gz", &gzip(&tar_fixture(&entries))).is_err());
        }
    }
    #[test]
    fn zip_rejects_traversal_absolute_duplicate_and_multiple_roots() {
        for names in [vec!["../SKILL.md"], vec!["/SKILL.md"], vec!["C:/SKILL.md"], vec!["a\\SKILL.md"], vec!["a/SKILL.md", "b/file"], vec!["a/b/SKILL.md"]] {
            let mut archive = zip::ZipWriter::new(std::io::Cursor::new(Vec::new()));
            for name in names { archive.start_file(name, zip::write::SimpleFileOptions::default()).unwrap(); archive.write_all(b"hello").unwrap(); }
            assert!(prepare("skill.zip", &archive.finish().unwrap().into_inner()).is_err());
        }
        let mut duplicate = zip::ZipWriter::new(std::io::Cursor::new(Vec::new()));
        for name in ["SKILL.md", "OTHER.md"] { duplicate.start_file(name, zip::write::SimpleFileOptions::default()).unwrap(); duplicate.write_all(b"hello").unwrap(); }
        let mut duplicate = duplicate.finish().unwrap().into_inner();
        let offsets = duplicate.windows(8).enumerate().filter_map(|(i, bytes)| (bytes == b"OTHER.md").then_some(i)).collect::<Vec<_>>();
        for offset in offsets { duplicate[offset..offset + 8].copy_from_slice(b"SKILL.md"); }
        assert!(prepare("skill.zip", &duplicate).is_err());
        let mut archive = zip::ZipWriter::new(std::io::Cursor::new(Vec::new()));
        archive.add_symlink("SKILL.md", "/etc/passwd", zip::write::SimpleFileOptions::default()).unwrap();
        assert!(prepare("skill.zip", &archive.finish().unwrap().into_inner()).is_err());
    }
    #[test]
    fn encrypted_zip_and_unix_devices_are_rejected() {
        let mut archive = zip::ZipWriter::new(std::io::Cursor::new(Vec::new()));
        archive.start_file("SKILL.md", zip::write::SimpleFileOptions::default()).unwrap(); archive.write_all(b"---\nname: example\n---\n").unwrap();
        let original = archive.finish().unwrap().into_inner();
        assert!(prepare("skill.zip", &original).is_ok());
        let central = original.windows(4).position(|bytes| bytes == b"PK\x01\x02").unwrap();
        let mut encrypted = original.clone(); encrypted[6] |= 1; encrypted[central + 8] |= 1;
        assert!(prepare("skill.zip", &encrypted).is_err());
        for mode in [0o020600u32, 0o060600, 0o010600, 0o140600] {
            let mut bytes = original.clone(); bytes[central + 5] = 3;
            bytes[central + 38..central + 42].copy_from_slice(&(mode << 16).to_le_bytes());
            assert!(prepare("skill.zip", &bytes).is_err());
        }
    }
    #[test]
    fn gzip_rejects_absolute_traversal_and_overdeep_paths() {
        for name in ["/SKILL.md".to_owned(), "../SKILL.md".into(), "a/../SKILL.md".into(), "C:/SKILL.md".into(), format!("{}/SKILL.md", std::iter::repeat_n("deep", 24).collect::<Vec<_>>().join("/"))] {
            let mut archive = tar_fixture(&[("SKILL.md", b"hello")]);
            if name.len() < 100 { archive[..100].fill(0); archive[..name.len()].copy_from_slice(name.as_bytes()); }
            else {
                // The generic path guard is also exercised beyond legacy TAR's name field.
                assert!(relative(&name).is_err()); continue;
            }
            archive[148..156].fill(b' ');
            let checksum: u32 = archive[..512].iter().map(|byte| u32::from(*byte)).sum();
            archive[148..156].copy_from_slice(format!("{checksum:06o}\0 ").as_bytes());
            assert!(prepare("skill.tar.gz", &gzip(&archive)).is_err());
        }
    }
    #[tokio::test]
    async fn upload_caps_and_expired_identity_are_enforced() {
        let root = tempfile::tempdir().unwrap();
        for size in [0, UPLOAD + 1] { assert!(begin(root.path(), "SKILL.md".into(), size, digest(b"a")).await.is_err()); }
        let begun = begin(root.path(), "SKILL.md".into(), 1, digest(b"a")).await.unwrap();
        let id = begun["upload_id"].as_str().unwrap().to_owned();
        assert!(chunk(root.path(), id.clone(), 0, STANDARD.encode(vec![0; CHUNK + 1]), digest(b"a")).await.is_err());
        let mut stale = *uuid::Uuid::parse_str(&id).unwrap().as_bytes(); stale[1] ^= 1;
        assert!(chunk(root.path(), uuid::Uuid::from_bytes(stale).to_string(), 0, STANDARD.encode(b"a"), digest(b"a")).await.is_err());
    }
    #[test] fn zip_and_gzip_roundtrip_and_expansion_budget() {
        let mut zip = zip::ZipWriter::new(std::io::Cursor::new(Vec::new()));
        zip.start_file("example/SKILL.md", zip::write::SimpleFileOptions::default()).unwrap();
        zip.write_all(b"hello").unwrap();
        assert!(prepare("skill.zip", &zip.finish().unwrap().into_inner()).is_ok());
        let archive = tar_fixture(&[("SKILL.md", b"---\nname: example\n---\n")]);
        let mut gzip = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::default());
        gzip.write_all(&archive).unwrap();
        assert!(prepare("skill.tgz", &gzip.finish().unwrap()).is_ok());
        let payload = vec![b'x'; 1024 * 1024];
        let archive = tar_fixture(&[("SKILL.md", &payload)]);
        let mut gzip = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::best());
        gzip.write_all(&archive).unwrap();
        assert!(prepare("skill.tar.gz", &gzip.finish().unwrap()).is_err());
    }
    #[test] fn tar_links_and_devices_are_rejected() {
        for kind in [tar::EntryType::Symlink, tar::EntryType::Link, tar::EntryType::Char, tar::EntryType::Block, tar::EntryType::Fifo] {
            let mut builder = tar::Builder::new(Vec::new());
            let mut header = tar::Header::new_gnu(); header.set_entry_type(kind); header.set_size(0); header.set_mode(0o600); header.set_link_name("/etc/passwd").unwrap(); header.set_cksum();
            builder.append_data(&mut header, "SKILL.md", std::io::empty()).unwrap();
            assert!(prepare("skill.tar", &builder.into_inner().unwrap()).is_err());
        }
    }
    #[test] fn extraction_budgets_fail_before_reading_payloads() {
        let root = tempfile::tempdir().unwrap();
        let mut extraction = Extraction { root: root.path().to_owned(), names: HashSet::new(), count: 0, total: 0, compressed: TOTAL };
        assert!(extraction.entry("large", false, FILE + 1, std::io::empty()).is_err());
        assert!(relative(&std::iter::repeat_n("deep", 25).collect::<Vec<_>>().join("/")).is_err());
        extraction.count = ENTRIES;
        assert!(extraction.entry("excess", true, 0, std::io::empty()).is_err());
        extraction.count = 0; extraction.total = TOTAL;
        assert!(extraction.entry("excess", false, 1, std::io::empty()).is_err());
    }
    #[tokio::test] async fn incomplete_and_corrupt_uploads_are_removed_on_finish() {
        let root = tempfile::tempdir().unwrap();
        for corrupt in [false, true] {
            let begun = begin(root.path(), "SKILL.md".into(), 1, digest(b"a")).await.unwrap(); let id = begun["upload_id"].as_str().unwrap().to_owned();
            if corrupt { chunk(root.path(), id.clone(), 0, STANDARD.encode(b"b"), digest(b"b")).await.unwrap(); }
            assert!(finish(root.path(), id.clone()).await.is_err());
            assert!(!stage(root.path(), &id).unwrap().exists());
        }
    }
    #[tokio::test] async fn private_url_and_redirect_targets_cannot_be_fetched() {
        for url in ["http://127.0.0.1/SKILL.md", "http://169.254.169.254/SKILL.md", "file:///etc/SKILL.md", "https://user:password@example.com/SKILL.md"] {
            assert!(download(url.into()).await.is_err());
        }
    }
    #[test] fn rejects_unsafe_paths_and_destinations() {
        for path in ["/etc/passwd", "../SKILL.md", "a/../SKILL.md", "C:/SKILL.md", "a\\SKILL.md", "./SKILL.md"] { assert!(relative(path).is_err(), "{path}"); }
        for ip in ["127.0.0.1", "10.0.0.1", "169.254.169.254", "0.0.0.0", "224.0.0.1", "100.64.0.1", "::1", "fc00::1", "fe80::1", "::ffff:127.0.0.1"] { assert!(!public_address(ip.parse().unwrap()), "{ip}"); }
        assert!(public_address("8.8.8.8".parse().unwrap()));
        for ip in ["2001::1", "2001:0:4136:e378::1", "2001:2::1", "2001:10::1", "2001:1f::1", "2001:20::1", "2001:2f::1", "2001:db8::1", "192.0.0.1", "192.0.2.1"] { assert!(!public_address(ip.parse().unwrap()), "{ip}"); }
        for ip in ["2001:4860:4860::8888", "2001:2:1::1", "2001:30::1", "2a00:1450::1", "192.0.1.1", "192.0.3.1"] { assert!(public_address(ip.parse().unwrap()), "{ip}"); }
    }
    #[test] fn git_archive_tarballs_skip_the_pax_global_header() {
        let prepared = prepare("example.tar.gz", include_bytes!("../tests/fixtures/skill-git-archive.tar.gz")).expect("git archive output installs");
        assert!(prepared.path.ends_with("example-skill") && prepared.path.join("SKILL.md").is_file());
        assert!(!prepared.path.parent().unwrap().join("pax_global_header").exists());
    }
    #[test] fn macos_finder_metadata_is_ignored() {
        let mut archive = zip::ZipWriter::new(std::io::Cursor::new(Vec::new()));
        for name in ["example/SKILL.md", "example/.DS_Store", "__MACOSX/", "__MACOSX/example/._SKILL.md", ".DS_Store"] {
            archive.start_file(name, zip::write::SimpleFileOptions::default()).unwrap(); archive.write_all(b"---\nname: example\n---\n").unwrap();
        }
        let prepared = prepare("example.zip", &archive.finish().unwrap().into_inner()).expect("Finder zip installs");
        assert!(prepared.path.ends_with("example") && !prepared.path.join(".DS_Store").exists());
        assert!(!prepared.path.parent().unwrap().join("__MACOSX").exists());
    }
    #[test] fn root_level_skill_requires_a_frontmatter_name() {
        for (filename, bytes) in [("SKILL.md", b"---\ndescription: unnamed\n---\nBody".to_vec()), ("SKILL.md", b"Body".to_vec()), ("skill.tar", tar_fixture(&[("SKILL.md", b"---\ndescription: unnamed\n---\n")]))] {
            assert!(prepare(filename, &bytes).err().unwrap().contains("frontmatter name"), "{filename}");
        }
        assert!(prepare("SKILL.md", b"---\r\nname: windows\r\ndescription: CRLF\r\n---\r\nBody").is_ok());
        assert!(prepare("skill.tar", &tar_fixture(&[("named/SKILL.md", b"Body")])).is_ok(), "nested roots fall back to their directory");
    }
    #[test] fn markdown_is_bounded_and_preserved() {
        let prepared = prepare("SKILL.md", b"---\nname: example\ndescription: Example\n---\nHello").unwrap();
        assert!(prepared.path.join("SKILL.md").is_file());
        assert!(prepare("SKILL.md", &vec![b'a'; FILE as usize + 1]).is_err());
    }
    fn tar_fixture(files: &[(&str, &[u8])]) -> Vec<u8> { let mut builder = tar::Builder::new(Vec::new()); for (name, bytes) in files { let mut header = tar::Header::new_gnu(); header.set_size(bytes.len() as u64); header.set_mode(0o600); header.set_cksum(); builder.append_data(&mut header, name, *bytes).unwrap(); } builder.into_inner().unwrap() }
    #[test] fn archive_requires_one_root_and_rejects_duplicates() {
        assert!(prepare("skill.tar", &tar_fixture(&[("one/SKILL.md", b"hello"), ("one/script.sh", b"echo hello")])).is_ok());
        for files in [vec![("one/SKILL.md", b"a".as_slice()), ("two/file", b"b".as_slice())], vec![("SKILL.md", b"a".as_slice()), ("SKILL.md", b"b".as_slice())], vec![("one/two/SKILL.md", b"a".as_slice())]] { assert!(prepare("skill.tar", &tar_fixture(&files)).is_err()); }
    }
    #[tokio::test] async fn upload_checks_hash_offset_and_final_digest() {
        let root = tempfile::tempdir().unwrap(); let bytes = b"---\nname: test\n---\n";
        let begun = begin(root.path(), "SKILL.md".into(), bytes.len() as u64, digest(bytes)).await.unwrap(); let id = begun["upload_id"].as_str().unwrap().to_owned();
        assert!(chunk(root.path(), id.clone(), 1, STANDARD.encode(bytes), digest(bytes)).await.is_err());
        assert!(chunk(root.path(), id.clone(), 0, STANDARD.encode(bytes), "0".repeat(64)).await.is_err());
        chunk(root.path(), id.clone(), 0, STANDARD.encode(bytes), digest(bytes)).await.unwrap();
        let prepared = finish(root.path(), id.clone()).await.unwrap(); assert_eq!(fs::read(prepared.path.join("SKILL.md")).unwrap(), bytes);
        assert!(!stage(root.path(), &id).unwrap().exists());
    }
    #[test] fn retention_removes_expired_stages_and_bounds_active_uploads() {
        let root = tempfile::tempdir().unwrap();
        let expired = root.path().join("expired"); fs::create_dir(&expired).unwrap();
        // Windows opens a directory only with backup semantics and write access to its attributes.
        #[cfg(unix)]
        let file = fs::File::open(&expired).unwrap();
        #[cfg(windows)]
        let file = { use std::os::windows::fs::OpenOptionsExt; const FILE_FLAG_BACKUP_SEMANTICS: u32 = 0x0200_0000; fs::OpenOptions::new().write(true).custom_flags(FILE_FLAG_BACKUP_SEMANTICS).open(&expired).unwrap() };
        file.set_times(fs::FileTimes::new().set_modified(SystemTime::now() - TTL - Duration::from_secs(1))).unwrap();
        drop(file);
        cleanup(root.path()).unwrap(); assert!(!expired.exists());
        for n in 0..STAGES { fs::create_dir(root.path().join(n.to_string())).unwrap(); }
        assert!(cleanup(root.path()).is_err());
    }
}
