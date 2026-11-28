//! Private, bounded CI files. Archives are inspected in place, never extracted or executed.
use std::{collections::{HashMap, HashSet}, fs::File, io::{Read, Seek, SeekFrom}, path::Path, time::{Duration, Instant}};
use noli_ui_api::{ForgeCacheContext, ForgeCiArchiveEntry, ForgeCiDataSelection, ForgeCiReportItem, ForgeCiReportOutcome};
use parking_lot::Mutex;
use sha2::{Digest, Sha256};
use tempfile::{NamedTempFile, TempDir};
use tokio_util::sync::CancellationToken;
use crate::{ForgeError, transport::download::{ARCHIVE_BYTES, LOG_WINDOW}};

pub const MAX_ENTRIES: usize = 256;
pub const MAX_ENTRY_BYTES: u64 = 16 * 1024 * 1024;
pub const MAX_EXPANDED_BYTES: u64 = 128 * 1024 * 1024;
pub const MAX_EXPANSION_RATIO: u64 = 100;
pub const RETENTION: Duration = Duration::from_secs(15 * 60);
const MAX_FILES: usize = 16;
const CACHE_BYTES: u64 = 128 * 1024 * 1024;
const XML_BYTES: u64 = 1024 * 1024;
const MAX_REPORT_ITEMS: usize = 2000;

struct CachedFile { _file: NamedTempFile, bytes: u64, context: ForgeCacheContext, selection: ForgeCiDataSelection, stored: Instant, removed: CancellationToken }
impl Drop for CachedFile { fn drop(&mut self) { self.removed.cancel(); } }
pub struct CiDataCache {
    root: TempDir, _lease: File, files: Mutex<HashMap<String, CachedFile>>, admissions: std::sync::Arc<tokio::sync::Semaphore>,
    #[cfg(test)]
    sync_hold: Mutex<Option<(std::sync::Arc<std::sync::Barrier>, std::sync::Arc<std::sync::Barrier>)>>,
}
impl CiDataCache {
    pub fn new(data_dir: &Path) -> Result<Self, ForgeError> {
        let metadata = std::fs::symlink_metadata(data_dir).map_err(storage)?;
        if !metadata.is_dir() || metadata.file_type().is_symlink() { return Err(invalid("CI data directory must be a real private directory.")); }
        // Reclaim only our unlocked cache directories. A live process keeps its
        // lease locked until every retained file has been removed.
        for entry in std::fs::read_dir(data_dir).map_err(storage)? {
            let entry = entry.map_err(storage)?;
            if !entry.file_name().to_string_lossy().starts_with("ci-private-") || !entry.file_type().map_err(storage)?.is_dir() { continue; }
            let lease_path = entry.path().join("lease");
            let Ok(metadata) = std::fs::symlink_metadata(&lease_path) else { continue; };
            if !metadata.is_file() || metadata.file_type().is_symlink() { continue; }
            let lease = noli_platform::fs::open_options().read(true).write(true).open(lease_path).map_err(storage)?;
            match lease.try_lock() {
                Ok(()) => std::fs::remove_dir_all(entry.path()).map_err(storage)?,
                Err(std::fs::TryLockError::WouldBlock) => {},
                Err(std::fs::TryLockError::Error(error)) => return Err(storage(error)),
            }
        }
        // tempfile creates a random, owner-only directory beneath the server data
        // directory. No untrusted archive name ever becomes a filesystem path.
        let root = tempfile::Builder::new().prefix("ci-private-").tempdir_in(data_dir).map_err(storage)?;
        let lease_path = root.path().join("lease");
        let lease = noli_platform::fs::open_options().create_new(true).read(true).write(true).open(&lease_path).map_err(storage)?;
        lease.try_lock().map_err(|_| invalid("Private CI cache lease is unavailable."))?;
        // A concurrent startup may reclaim a just-created, not-yet-locked
        // directory. Fail closed rather than writing into an unleased cache.
        if !lease_path.exists() { return Err(invalid("Private CI cache was reclaimed during startup.")); }
        Ok(Self { root, _lease: lease, files: Mutex::new(HashMap::new()), admissions: std::sync::Arc::new(tokio::sync::Semaphore::new(2)),
            #[cfg(test)] sync_hold: Mutex::new(None),
        })
    }
    pub async fn admit(&self, cancel: &CancellationToken) -> Result<tokio::sync::OwnedSemaphorePermit, ForgeError> {
        tokio::select! {
            biased;
            _ = cancel.cancelled() => Err(ForgeError::Cancelled("CI data request cancelled.".into())),
            permit = self.admissions.clone().acquire_owned() => permit.map_err(|_| invalid("CI byte storage is shutting down.")),
        }
    }
    pub fn stage(&self) -> Result<NamedTempFile, ForgeError> {
        tempfile::Builder::new().prefix("pending-").tempfile_in(self.root.path()).map_err(storage)
    }
    /// Call only after the final actor, repository and selected-attempt fence.
    /// The file remains private and publication consists only of an opaque ticket.
    pub fn install(&self, file: NamedTempFile, context: ForgeCacheContext, selection: ForgeCiDataSelection) -> Result<(String, CancellationToken), ForgeError> {
        selection.run.validate_for(&context).map_err(invalid)?;
        selection.job.validate_for(&context).map_err(invalid)?;
        if file.path().parent() != Some(self.root.path()) { return Err(invalid("CI file is outside its private cache.")); }
        let bytes = file.as_file().metadata().map_err(storage)?.len();
        if bytes > ARCHIVE_BYTES as u64 { return Err(invalid("CI file exceeds its storage bound.")); }
        // Durability and file identity work must finish before taking the index lock.
        #[cfg(test)]
        {
            let hold = self.sync_hold.lock().take();
            if let Some((entered, release)) = hold { entered.wait(); release.wait(); }
        }
        file.as_file().sync_all().map_err(storage)?;
        let identity = serde_json::to_vec(&(&context, &selection, file.path().file_name().and_then(|n| n.to_str()))).map_err(|_| invalid("Cannot encode CI cache identity."))?;
        let ticket = format!("{:x}", Sha256::digest(identity));
        let removed = CancellationToken::new();
        let mut files = self.files.lock();
        while files.len() >= MAX_FILES || files.values().map(|entry| entry.bytes).sum::<u64>().saturating_add(bytes) > CACHE_BYTES {
            let oldest = files.iter().min_by_key(|(_, entry)| entry.stored).map(|(key, _)| key.clone()).ok_or_else(|| invalid("CI cache bound is inconsistent."))?;
            let evicted = files.remove(&oldest);
            // NamedTempFile drops can unlink files. Never do that under the index lock.
            drop(files);
            drop(evicted);
            files = self.files.lock();
        }
        let replaced = files.insert(ticket.clone(), CachedFile { _file: file, bytes, context, selection, stored: Instant::now(), removed: removed.clone() });
        drop(files);
        drop(replaced);
        Ok((ticket, removed))
    }
    pub fn remove(&self, ticket: &str, context: &ForgeCacheContext, selection: &ForgeCiDataSelection) {
        let removed = {
            let mut files = self.files.lock();
            if files.get(ticket).is_some_and(|entry| entry.context == *context && entry.selection == *selection) { files.remove(ticket) } else { None }
        };
        drop(removed);
    }
}
fn storage(_: std::io::Error) -> ForgeError { ForgeError::Failed("Private CI file storage failed.".into()) }
fn invalid(message: &str) -> ForgeError { ForgeError::Failed(message.into()) }
fn active(cancel: &CancellationToken, start: Instant) -> Result<(), ForgeError> {
    if cancel.is_cancelled() { return Err(ForgeError::Cancelled("CI archive inspection cancelled.".into())); }
    if start.elapsed() > Duration::from_secs(15) { return Err(invalid("CI archive inspection exceeded its time bound.")); }
    Ok(())
}
fn u16le(bytes: &[u8]) -> u16 { u16::from_le_bytes([bytes[0], bytes[1]]) }
fn u32le(bytes: &[u8]) -> u32 { u32::from_le_bytes([bytes[0], bytes[1], bytes[2], bytes[3]]) }

/// Read the fixed-size central-directory records before ZipArchive allocates its
/// index. ZIP64, split archives and unbounded names/extra fields are not accepted.
fn preflight(file: &mut File) -> Result<(usize, u64), ForgeError> {
    let length = file.metadata().map_err(storage)?.len();
    if length > ARCHIVE_BYTES as u64 || length < 22 { return Err(invalid("Artifact is not a bounded ZIP archive.")); }
    let tail_len = length.min(65_557) as usize;
    file.seek(SeekFrom::End(-(tail_len as i64))).map_err(storage)?;
    let mut tail = vec![0; tail_len]; file.read_exact(&mut tail).map_err(storage)?;
    let end = (0..=tail_len - 22).rev().find(|&i| tail[i..i + 4] == *b"PK\x05\x06" && i + 22 + u16le(&tail[i + 20..]) as usize == tail_len)
        .ok_or_else(|| invalid("ZIP central directory is missing or ambiguous."))?;
    let record = &tail[end..];
    let count = u16le(&record[10..]) as usize;
    let size = u32le(&record[12..]) as u64;
    let offset = u32le(&record[16..]) as u64;
    if u16le(&record[4..]) != 0 || u16le(&record[6..]) != 0 || u16le(&record[8..]) as usize != count
        || count > MAX_ENTRIES || size > 3 * 1024 * 1024 || offset.checked_add(size) != Some(length - tail_len as u64 + end as u64) {
        return Err(invalid("Artifact exceeds the entry bound or uses unsupported split/ZIP64 storage."));
    }
    file.seek(SeekFrom::Start(offset)).map_err(storage)?;
    let mut consumed = 0u64;
    for _ in 0..count {
        let mut header = [0u8; 46]; file.read_exact(&mut header).map_err(storage)?;
        if header[..4] != *b"PK\x01\x02" { return Err(invalid("Invalid ZIP entry index.")); }
        let name = u16le(&header[28..]) as u64; let extra = u16le(&header[30..]) as u64; let comment = u16le(&header[32..]) as u64;
        if name == 0 || name > 1024 || extra > 4096 || comment > 4096 || u16le(&header[34..]) != 0
            || u32le(&header[20..]) == u32::MAX || u32le(&header[24..]) == u32::MAX || u32le(&header[42..]) == u32::MAX {
            return Err(invalid("ZIP metadata exceeds its bound or requires ZIP64."));
        }
        consumed += 46 + name + extra + comment;
        if consumed > size { return Err(invalid("ZIP index escapes its declared bounds.")); }
        file.seek(SeekFrom::Current((name + extra + comment) as i64)).map_err(storage)?;
    }
    if consumed != size { return Err(invalid("ZIP entry count disagrees with its index.")); }
    file.seek(SeekFrom::Start(0)).map_err(storage)?;
    Ok((count, offset))
}
fn safe_name(name: &str) -> bool {
    let trimmed = name.strip_suffix('/').unwrap_or(name);
    !trimmed.is_empty() && name.len() <= 1024 && !name.contains(['\\', ':']) && !name.chars().any(char::is_control)
        && !trimmed.split('/').any(|part| part.is_empty() || matches!(part, "." | "..") || part.ends_with([' ', '.']))
}
pub struct InspectedArchive {
    pub entries: Vec<ForgeCiArchiveEntry>,
    pub expanded_bytes: u64,
    pub reports: Vec<ForgeCiReportItem>,
    pub junit_files: usize,
    pub reports_complete: bool,
}

pub fn inspect_archive(file: &mut File, junit: bool, cancel: &CancellationToken) -> Result<InspectedArchive, ForgeError> {
    let start = Instant::now(); active(cancel, start)?;
    let (count, central_start) = preflight(file)?;
    let mut archive = zip::ZipArchive::new(file).map_err(|_| invalid("Artifact is not a readable ZIP archive."))?;
    if archive.len() != count { return Err(invalid("ZIP entry count changed during inspection.")); }
    let mut names = HashSet::with_capacity(count);
    let mut spans = Vec::with_capacity(count);
    let mut result = InspectedArchive { entries: Vec::with_capacity(count), expanded_bytes: 0, reports: Vec::new(), junit_files: 0, reports_complete: true };
    let mut xml_budget = XML_BYTES;
    let mut buffer = [0u8; 16 * 1024];
    for index in 0..count {
        active(cancel, start)?;
        let mut entry = archive.by_index(index).map_err(|_| invalid("ZIP entry is encrypted, corrupt or unsupported."))?;
        let name = entry.name().map_err(|_| invalid("ZIP entry name is not decodable."))?.into_owned();
        let mode = entry.unix_mode().unwrap_or(0) & 0o170000;
        if !safe_name(&name) || entry.enclosed_name().is_none() || !names.insert(name.trim_end_matches('/').to_lowercase())
            || entry.encrypted() || entry.is_symlink() || !matches!(mode, 0 | 0o100000 | 0o040000)
            || entry.size() > MAX_ENTRY_BYTES || entry.size() > entry.compressed_size().saturating_mul(MAX_EXPANSION_RATIO)
            || entry.is_dir() && entry.size() != 0 || !matches!(entry.compression(), zip::CompressionMethod::Stored | zip::CompressionMethod::Deflated) {
            return Err(invalid("Artifact contains unsafe paths, unsupported entries or excessive expansion."));
        }
        let data_start = entry.data_start().ok_or_else(|| invalid("ZIP entry has no data offset."))?;
        let end = data_start.checked_add(entry.compressed_size()).ok_or_else(|| invalid("ZIP entry offset overflow."))?;
        if entry.header_start() >= data_start || end > central_start { return Err(invalid("ZIP entry escapes its data region.")); }
        spans.push((entry.header_start(), end));
        result.expanded_bytes = result.expanded_bytes.checked_add(entry.size()).filter(|n| *n <= MAX_EXPANDED_BYTES)
            .ok_or_else(|| invalid("Artifact exceeds the expanded byte limit."))?;
        let inspect_xml = junit && !entry.is_dir() && name.to_ascii_lowercase().ends_with(".xml");
        let retain_xml = inspect_xml && entry.size() <= xml_budget && result.junit_files < 16;
        if inspect_xml && !retain_xml { result.reports_complete = false; }
        let mut xml = Vec::with_capacity(if retain_xml { entry.size() as usize } else { 0 });
        let mut read = 0u64;
        loop {
            active(cancel, start)?;
            let length = entry.read(&mut buffer).map_err(|_| invalid("ZIP decompression or checksum validation failed."))?;
            if length == 0 { break; }
            read += length as u64;
            if read > entry.size() || read > MAX_ENTRY_BYTES { return Err(invalid("ZIP entry expands beyond its declared byte bound.")); }
            if retain_xml { xml.extend_from_slice(&buffer[..length]); }
        }
        if read != entry.size() { return Err(invalid("ZIP entry size disagrees with its content.")); }
        if retain_xml {
            xml_budget -= read;
            if let Some((items, complete)) = parse_junit(&xml, &name)? {
                result.junit_files += 1;
                result.reports_complete &= complete;
                if result.reports.len() + items.len() > MAX_REPORT_ITEMS { return Err(invalid("JUnit report exceeds the test-case limit.")); }
                result.reports.extend(items);
            }
        }
        result.entries.push(ForgeCiArchiveEntry { name, bytes: read, directory: entry.is_dir() });
    }
    spans.sort_unstable();
    if spans.windows(2).any(|pair| pair[0].1 > pair[1].0) { return Err(invalid("ZIP entries overlap.")); }
    Ok(result)
}

pub fn read_log(file: &mut File) -> Result<Vec<u8>, ForgeError> {
    file.seek(SeekFrom::Start(0)).map_err(storage)?;
    let mut bytes = Vec::with_capacity(LOG_WINDOW);
    file.take(LOG_WINDOW as u64 + 1).read_to_end(&mut bytes).map_err(storage)?;
    if bytes.len() > LOG_WINDOW { return Err(invalid("Cached log exceeds its window bound.")); }
    Ok(bytes)
}
pub fn parse_junit(bytes: &[u8], source: &str) -> Result<Option<(Vec<ForgeCiReportItem>, bool)>, ForgeError> {
    if bytes.len() as u64 > XML_BYTES { return Err(invalid("JUnit report exceeds the XML byte limit.")); }
    let text = std::str::from_utf8(bytes).map_err(|_| invalid("JUnit report is not UTF-8."))?;
    let options = roxmltree::ParsingOptions { allow_dtd: false, nodes_limit: 20_000, ..Default::default() };
    let document = roxmltree::Document::parse_with_options(text, options).map_err(|_| invalid("JUnit XML is invalid, contains a DTD or exceeds the node limit."))?;
    if !matches!(document.root_element().tag_name().name(), "testsuite" | "testsuites") { return Ok(None); }
    let mut items = Vec::new();
    let mut complete = true;
    for case in document.descendants().filter(|node| node.has_tag_name("testcase")) {
        if items.len() >= MAX_REPORT_ITEMS { return Err(invalid("JUnit report exceeds the test-case limit.")); }
        let failure = case.children().find(|node| node.has_tag_name("failure") || node.has_tag_name("error"));
        let skipped = case.children().any(|node| node.has_tag_name("skipped"));
        let outcome = if failure.is_some() { ForgeCiReportOutcome::Failed } else if skipped { ForgeCiReportOutcome::Skipped } else { ForgeCiReportOutcome::Passed };
        items.push(ForgeCiReportItem {
            name: crate::ci_data::display_text(case.attribute("name").unwrap_or("Unnamed test"), 512),
            suite: case.attribute("classname").map(|v| crate::ci_data::display_text(v, 512)), outcome,
            message: failure.and_then(|node| node.attribute("message").or_else(|| node.text())).map(|v| crate::ci_data::display_text(v, 4096)),
            path: Some(crate::ci_data::display_text(case.attribute("file").unwrap_or(source), 1024)),
            line: case.attribute("line").and_then(|value| value.parse().ok()),
        });
    }
    // Account at each direct-child boundary. Parent aggregate declarations include
    // child suite totals, including defects whose testcase details are missing.
    let suites: Vec<_> = document.descendants().filter(|node| node.has_tag_name("testsuite") || node.has_tag_name("testsuites")).collect();
    let mut totals: std::collections::HashMap<roxmltree::NodeId, [u64; 4]> = std::collections::HashMap::with_capacity(suites.len());
    for suite in suites.into_iter().rev() {
        let mut counts = [0_u64; 4]; // tests, failures, errors, skipped
        let mut suite_failure = false;
        for child in suite.children().filter(|node| node.is_element()) {
            if child.has_tag_name("testcase") {
                counts[0] += 1;
                for (index, tag) in [(1, "failure"), (2, "error"), (3, "skipped")] {
                    counts[index] += u64::from(child.children().any(|node| node.has_tag_name(tag)));
                }
            } else if child.has_tag_name("testsuite") || child.has_tag_name("testsuites") {
                if let Some(child_counts) = totals.get(&child.id()) {
                    for (total, child_total) in counts.iter_mut().zip(child_counts) {
                        *total = total.checked_add(*child_total).ok_or_else(|| invalid("JUnit aggregate counts overflow."))?;
                    }
                }
            } else if child.has_tag_name("failure") || child.has_tag_name("error") {
                counts[if child.has_tag_name("failure") { 1 } else { 2 }] += 1;
                suite_failure = true;
            }
        }
        for (index, key) in ["tests", "failures", "errors", "skipped"].into_iter().enumerate() {
            if let Some(value) = suite.attribute(key) {
                let declared = value.parse::<u64>().map_err(|_| invalid("JUnit aggregate count is invalid."))?;
                if declared != counts[index] { complete = false; }
                if matches!(index, 1 | 2) && declared > counts[index] { suite_failure = true; }
                counts[index] = counts[index].max(declared);
            }
        }
        totals.insert(suite.id(), counts);
        if suite_failure {
            if items.len() >= MAX_REPORT_ITEMS { return Err(invalid("JUnit report exceeds the test-case limit.")); }
            items.push(ForgeCiReportItem { name: crate::ci_data::display_text(suite.attribute("name").unwrap_or("Test suite"), 512), suite: None,
                outcome: ForgeCiReportOutcome::Failed, message: Some("The suite reported failures outside its test-case details.".into()), path: Some(crate::ci_data::display_text(source, 1024)), line: None });
        }
    }
    Ok(Some((items, complete)))
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
    use super::*;
    use serde_json::json;
    use std::sync::{Arc, Barrier};

    #[test]
    fn artifact_install_durability_never_holds_the_file_index_lock() {
        let directory = tempfile::tempdir().unwrap();
        let cache = Arc::new(CiDataCache::new(directory.path()).unwrap());
        let context: ForgeCacheContext = serde_json::from_value(json!({
            "repository":{"origin":"https://forge.test","id":{"provider":"gitlab","project_id":"42"}},
            "account":"0199d3a0-0000-7000-8000-000000000180","authorization_generation":1,"binding_generation":1,"origin_revision":1,"ca_policy":null
        })).unwrap();
        let handle = |kind, id| json!({"origin":"https://forge.test","account":"0199d3a0-0000-7000-8000-000000000180","repository":{"provider":"gitlab","project_id":"42"},
            "kind":kind,"resource":{"type":"gitlab","id":id},"web_url":"https://forge.test/group/project"});
        let selection: ForgeCiDataSelection = serde_json::from_value(json!({
            "run":handle("pipeline","1"),"job":handle("job","2"),"sha":"a".repeat(40),"attempt":null
        })).unwrap();
        let (previous, _) = cache.install(cache.stage().unwrap(), context.clone(), selection.clone()).unwrap();
        let entered = Arc::new(Barrier::new(2));
        let release = Arc::new(Barrier::new(2));
        *cache.sync_hold.lock() = Some((entered.clone(), release.clone()));
        let writer = cache.clone();
        let file = cache.stage().unwrap();
        let write_context = context.clone(); let write_selection = selection.clone();
        let install = std::thread::spawn(move || writer.install(file, write_context, write_selection));
        entered.wait();
        let lock_free = cache.files.try_lock().is_some();
        // Always release the gated writer, even when the assertion will fail.
        release.wait();
        let (ticket, _) = install.join().unwrap().unwrap();
        assert!(lock_free, "fsync must not serialize other ticket operations");
        cache.remove(&previous, &context, &selection);
        cache.remove(&ticket, &context, &selection);
        assert!(cache.files.lock().is_empty());
    }
}
