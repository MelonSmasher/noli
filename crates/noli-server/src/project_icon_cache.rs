//! Validated, content-addressed PNG storage. PNGs and manifests are durably
//! published in that order; unreferenced PNGs are reclaimed only after a durable
//! manifest replacement or removal.
use std::collections::HashSet;
#[cfg(unix)]
use std::fs::OpenOptions;
use std::io::{Read, Write};
#[cfg(unix)]
use std::os::unix::fs::OpenOptionsExt;
use std::path::Path;
use base64::Engine;
use noli_ui_api::{ProjectIconAsset, ProjectIconVariant};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

pub(super) const SIZES: [u32; 8] = [16, 18, 26, 32, 36, 52, 54, 78];
const PNG_LIMIT: usize = 64 * 1024;
const RECORD_LIMIT: usize = 16 * 1024;
const MAX_RECORDS: usize = 4096;

pub(super) fn hash(bytes: &[u8]) -> String { format!("{:x}", Sha256::digest(bytes)) }
pub(super) fn valid_hash(value: &str) -> bool {
    value.len() == 64 && value.bytes().all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
}
fn png(data_url: &str) -> Option<Vec<u8>> {
    let encoded = data_url.strip_prefix("data:image/png;base64,")?;
    if encoded.len() > PNG_LIMIT * 4 / 3 + 4 { return None; }
    let bytes = base64::engine::general_purpose::STANDARD.decode(encoded).ok()?;
    (bytes.len() <= PNG_LIMIT).then_some(bytes)
}
fn valid_png(bytes: &[u8], size: u32) -> bool {
    let Ok(mut reader) = image::ImageReader::new(std::io::Cursor::new(bytes)).with_guessed_format() else { return false; };
    if reader.format() != Some(image::ImageFormat::Png) { return false; }
    let mut limits = image::Limits::default();
    limits.max_image_width = Some(78);
    limits.max_image_height = Some(78);
    limits.max_alloc = Some(1024 * 1024);
    reader.limits(limits);
    reader.decode().is_ok_and(|image| image.width() == size && image.height() == size)
}
pub(super) fn validate(asset: &ProjectIconAsset) -> bool {
    if !valid_hash(&asset.source_hash) || asset.path.len() > 4096 || asset.variants.len() != SIZES.len() { return false; }
    let mut seen = HashSet::new();
    for variant in &asset.variants {
        if !SIZES.contains(&variant.size) || !seen.insert(variant.size) || !valid_hash(&variant.hash) { return false; }
        let Some(bytes) = png(&variant.data_url) else { return false; };
        if hash(&bytes) != variant.hash || !valid_png(&bytes, variant.size) { return false; }
    }
    asset.variants.iter().find(|variant| variant.size == 32).is_some_and(|variant| variant.data_url == asset.data_url)
}

#[derive(Serialize, Deserialize)]
struct Variant { size: u32, hash: String }
#[derive(Serialize, Deserialize)]
struct Record {
    path: String,
    source_hash: String,
    variants: Vec<Variant>,
    checked_ms: u64,
    #[serde(default)]
    transient: bool,
}
fn now() -> u64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap_or_default().as_millis().try_into().unwrap_or(u64::MAX)
}
fn read_bytes(path: &Path, limit: usize) -> Option<Vec<u8>> {
    let file = noli_platform::fs::open_no_follow(path).ok()?;
    if !file.metadata().ok()?.is_file() || file.metadata().ok()?.len() > limit as u64 { return None; }
    let mut bytes = Vec::new();
    file.take((limit + 1) as u64).read_to_end(&mut bytes).ok()?;
    (bytes.len() <= limit).then_some(bytes)
}
fn record(dir: &Path, key: &str) -> Option<Record> {
    serde_json::from_slice(&read_bytes(&dir.join("records").join(format!("{key}.json")), RECORD_LIMIT)?).ok()
}
/// A missing remote source is represented explicitly to distinguish it from
/// temporary network/authentication failures. This marker never carries pixels.
pub(super) fn load(dir: &Path, key: &str) -> Option<(Option<ProjectIconAsset>, u64)> {
    let record = record(dir, key)?;
    if record.source_hash.is_empty() && record.variants.is_empty() { return Some((None, record.checked_ms)); }
    if !valid_hash(&record.source_hash) || record.variants.len() != SIZES.len() { return None; }
    let mut variants = Vec::with_capacity(SIZES.len());
    for variant in record.variants {
        if !valid_hash(&variant.hash) { return None; }
        let bytes = read_bytes(&dir.join("png").join(format!("{}.png", variant.hash)), PNG_LIMIT)?;
        variants.push(ProjectIconVariant { size: variant.size, hash: variant.hash, data_url: format!("data:image/png;base64,{}", base64::engine::general_purpose::STANDARD.encode(bytes)) });
    }
    let data_url = variants.iter().find(|variant| variant.size == 32)?.data_url.clone();
    let asset = ProjectIconAsset { path: record.path, source_hash: record.source_hash, data_url, variants };
    validate(&asset).then_some((Some(asset), record.checked_ms))
}
pub(super) fn fresh(checked_ms: u64, seconds: u64) -> bool { now().saturating_sub(checked_ms) < seconds * 1000 }
fn sync_directory(path: &Path) -> Option<()> {
    #[cfg(test)]
    if durability_tests::fail_sync(path) { return None; }
    #[cfg(unix)]
    { OpenOptions::new().read(true).custom_flags(nix::libc::O_DIRECTORY | nix::libc::O_NOFOLLOW)
        .open(path).ok()?.sync_all().ok() }
    #[cfg(windows)]
    { noli_platform::fs::sync_dir(path).ok() }
}
fn stage(path: &Path, bytes: &[u8]) -> Option<()> {
    let mut temporary = tempfile::NamedTempFile::new_in(path.parent()?).ok()?;
    temporary.write_all(bytes).ok()?;
    temporary.as_file().sync_all().ok()?;
    temporary.persist(path).ok()?;
    Some(())
}
fn atomic(path: &Path, bytes: &[u8]) -> Option<()> {
    stage(path, bytes)?;
    sync_directory(path.parent()?)
}
/// All readers of manifests/PNGs participate in the same lock so collection
/// cannot race a manifest replacement or the reconstruction of a response.
pub(super) fn locked<T>(dir: &Path, operation: impl FnOnce() -> T) -> Option<T> {
    for path in [dir.to_path_buf(), dir.join("records"), dir.join("png")] {
        match std::fs::symlink_metadata(&path) {
            Ok(metadata) if metadata.is_dir() && !metadata.file_type().is_symlink() => {},
            Ok(_) => return None,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => { std::fs::create_dir(&path).ok()?; },
            Err(_) => return None,
        }
    }
    // Sync existing entries too: an earlier attempt may have created these
    // directories but failed to confirm their durability.
    sync_directory(dir)?;
    sync_directory(dir.parent()?)?;
    let mut options = noli_platform::fs::open_options();
    options.read(true).write(true).create(true).truncate(false);
    #[cfg(unix)]
    options.custom_flags(nix::libc::O_NOFOLLOW | nix::libc::O_NONBLOCK);
    let file = options.open(dir.join("lock")).ok()?;
    if !file.metadata().ok()?.is_file() { return None; }
    fs2::FileExt::lock_exclusive(&file).ok()?;
    let result = operation();
    let _ = fs2::FileExt::unlock(&file);
    Some(result)
}
pub(super) fn store(dir: &Path, key: &str, asset: Option<&ProjectIconAsset>) -> bool {
    store_record(dir, key, asset, false)
}
fn store_record(dir: &Path, key: &str, asset: Option<&ProjectIconAsset>, transient: bool) -> bool {
    if asset.is_some_and(|asset| !validate(asset)) { return false; }
    let target = dir.join("records").join(format!("{key}.json"));
    if !target.exists() && std::fs::read_dir(dir.join("records")).ok().is_none_or(|entries| entries.take(MAX_RECORDS + 1).count() >= MAX_RECORDS) { return false; }
    let mut record = Record { path: String::new(), source_hash: String::new(), variants: Vec::new(), checked_ms: now(), transient };
    if let Some(asset) = asset {
        record.path = asset.path.clone();
        record.source_hash = asset.source_hash.clone();
        for variant in &asset.variants {
            let Some(bytes) = png(&variant.data_url) else { return false; };
            let target = dir.join("png").join(format!("{}.png", variant.hash));
            if read_bytes(&target, PNG_LIMIT).is_none_or(|existing| existing != bytes) && stage(&target, &bytes).is_none() { return false; }
            record.variants.push(Variant { size: variant.size, hash: variant.hash.clone() });
        }
    }
    // Matching blobs may have come from a write whose directory sync failed.
    // Confirm every PNG entry before publishing a manifest that refers to it.
    if sync_directory(&dir.join("png")).is_none() { return false; }
    let Ok(bytes) = serde_json::to_vec(&record) else { return false; };
    if atomic(&target, &bytes).is_none() { return false; }
    collect(dir);
    true
}

pub(super) fn failed(dir: &Path, key: &str) -> bool { record(dir, key).is_some_and(|record| record.transient) }
pub(super) fn store_failure(dir: &Path, key: &str) {
    // Publish the failure flag with the marker, never an intermediate
    // definitive-missing record that could survive a crash or sync failure.
    let _ = store_record(dir, key, None, true);
}
/// Confirm a visible manifest state even when no unlink is needed. A previous
/// replacement may have failed its sync before making this source obsolete.
pub(super) fn confirm_manifest_changes(dir: &Path) -> bool {
    sync_directory(&dir.join("records")).is_some()
}
pub(super) fn remove(dir: &Path, key: &str) -> bool {
    if let Err(error) = std::fs::remove_file(dir.join("records").join(format!("{key}.json")))
        && error.kind() != std::io::ErrorKind::NotFound { return false; }
    // A failed sync leaves the removal visible but not confirmed durable. Keep
    // the old blobs; a later collection must cross the same barrier before GC.
    if !confirm_manifest_changes(dir) { return false; }
    collect(dir);
    true
}

pub(super) fn authoritative_reference(dir: &Path, source_hash: &str) -> bool {
    let Ok(entries) = std::fs::read_dir(dir.join("records")) else { return true; };
    for entry in entries {
        let Ok(entry) = entry else { return true; };
        let name = entry.file_name();
        let Some(name) = name.to_str() else { return true; };
        if !(name.starts_with("local-") || name.starts_with("remote-")) { continue; }
        let Some(bytes) = read_bytes(&entry.path(), RECORD_LIMIT) else { return true; };
        let Ok(record) = serde_json::from_slice::<Record>(&bytes) else { return true; };
        if record.source_hash == source_hash { return true; }
    }
    false
}

pub(super) fn retain(dir: &Path, keep: &HashSet<String>) {
    if let Ok(entries) = std::fs::read_dir(dir.join("records")) {
        for entry in entries.flatten() {
            let path = entry.path();
            if path.extension().is_some_and(|extension| extension == "json")
                && path.file_stem().and_then(|stem| stem.to_str()).is_some_and(|stem| !keep.contains(stem)) { let _ = std::fs::remove_file(path); }
        }
    }
    collect(dir);
}
/// Reference-based collection also reclaims abandoned atomic-write files after
/// a restart. Only files within the server-owned thumbnail cache are removed.
pub(super) fn collect(dir: &Path) {
    let mut live = HashSet::new();
    let Ok(entries) = std::fs::read_dir(dir.join("records")) else { return; };
    for entry in entries {
        let Ok(entry) = entry else { return; };
        if entry.path().extension().is_some_and(|extension| extension == "json") {
            let record = read_bytes(&entry.path(), RECORD_LIMIT).and_then(|bytes| serde_json::from_slice::<Record>(&bytes).ok());
            let Some(record) = record else {
                if std::fs::remove_file(entry.path()).is_err() { return; }
                continue;
            };
            live.extend(record.variants.into_iter().map(|variant| variant.hash));
        } else if std::fs::remove_file(entry.path()).is_err() { return; }
    }
    // This also fences replacements/removals whose caller observed a sync
    // failure. Never reclaim blobs while an older manifest could reappear.
    if sync_directory(&dir.join("records")).is_none() { return; }
    if let Ok(entries) = std::fs::read_dir(dir.join("png")) {
        for entry in entries.flatten() {
            let path = entry.path();
            let referenced = path.extension().is_some_and(|extension| extension == "png") && path.file_stem().and_then(|stem| stem.to_str()).is_some_and(|stem| live.contains(stem));
            if !referenced { let _ = std::fs::remove_file(path); }
        }
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod durability_tests {
    use super::*;
    use std::cell::RefCell;
    use std::path::PathBuf;

    // Exercise real writes, renames and unlinks, failing only the requested
    // directory durability barrier. This is not a power-loss simulator.
    thread_local! {
        static FAILED_DIRECTORY: RefCell<Option<PathBuf>> = const { RefCell::new(None) };
    }
    pub(super) fn fail_sync(path: &Path) -> bool {
        FAILED_DIRECTORY.with(|failed| failed.borrow().as_deref() == Some(path))
    }
    struct FailSync;
    impl FailSync {
        fn new(path: PathBuf) -> Self {
            FAILED_DIRECTORY.with(|failed| {
                assert!(failed.borrow().is_none());
                *failed.borrow_mut() = Some(path);
            });
            Self
        }
    }
    impl Drop for FailSync {
        fn drop(&mut self) { FAILED_DIRECTORY.with(|failed| *failed.borrow_mut() = None); }
    }
    fn asset(color: &str) -> ProjectIconAsset {
        super::super::thumbnails("logo.svg".into(), format!("<svg width=\"20\" height=\"20\"><rect width=\"20\" height=\"20\" fill=\"{color}\"/></svg>").as_bytes()).unwrap()
    }
    fn assert_blobs(dir: &Path, asset: &ProjectIconAsset, present: bool) {
        for variant in &asset.variants {
            assert_eq!(dir.join("png").join(format!("{}.png", variant.hash)).exists(), present);
        }
    }
    fn save(dir: &Path, asset: &ProjectIconAsset) -> bool {
        locked(dir, || store(dir, "shared-test", Some(asset))).unwrap()
    }

    #[test]
    fn png_sync_failure_does_not_publish_manifest_and_retry_confirms_existing_blobs() {
        let root = tempfile::tempdir().unwrap(); let dir = root.path().join("icons");
        let first = asset("red"); let second = asset("blue");
        assert!(save(&dir, &first));
        let failure = FailSync::new(dir.join("png"));
        assert!(!save(&dir, &second));
        assert_eq!(load(&dir, "shared-test").unwrap().0, Some(first.clone()));
        assert_blobs(&dir, &first, true);
        assert_blobs(&dir, &second, true);
        // Retrying with matching, already-staged bytes must still sync PNGs.
        assert!(!save(&dir, &second));
        assert_eq!(load(&dir, "shared-test").unwrap().0, Some(first.clone()));
        drop(failure);
        assert!(save(&dir, &second));
        assert_eq!(load(&dir, "shared-test").unwrap().0, Some(second));
        assert_blobs(&dir, &first, false);
    }

    #[test]
    fn manifest_sync_failure_preserves_previous_blobs_until_collection_can_sync() {
        let root = tempfile::tempdir().unwrap(); let dir = root.path().join("icons");
        let first = asset("red"); let second = asset("blue");
        assert!(save(&dir, &first));
        let failure = FailSync::new(dir.join("records"));
        assert!(!save(&dir, &second));
        // Rename is visible despite failure, so both generations must survive.
        assert_eq!(load(&dir, "shared-test").unwrap().0, Some(second.clone()));
        assert_blobs(&dir, &first, true);
        assert_blobs(&dir, &second, true);
        assert!(!locked(&dir, || confirm_manifest_changes(&dir)).unwrap(), "superseded-source acknowledgement cannot bypass a failed manifest barrier");
        locked(&dir, || collect(&dir)).unwrap();
        assert_blobs(&dir, &first, true);
        drop(failure);
        assert!(locked(&dir, || confirm_manifest_changes(&dir)).unwrap());
        locked(&dir, || collect(&dir)).unwrap();
        assert_blobs(&dir, &first, false);
        assert_eq!(load(&dir, "shared-test").unwrap().0, Some(second));
    }

    #[test]
    fn removal_and_retention_sync_failures_defer_blob_reclamation() {
        let root = tempfile::tempdir().unwrap(); let dir = root.path().join("icons");
        let icon = asset("red");
        assert!(save(&dir, &icon));
        let failure = FailSync::new(dir.join("records"));
        assert!(!locked(&dir, || remove(&dir, "shared-test")).unwrap());
        assert!(load(&dir, "shared-test").is_none());
        locked(&dir, || collect(&dir)).unwrap();
        assert_blobs(&dir, &icon, true);
        drop(failure);
        assert!(locked(&dir, || remove(&dir, "shared-test")).unwrap(), "retry of visible removal confirms durability");
        assert_blobs(&dir, &icon, false);

        assert!(save(&dir, &icon));
        let failure = FailSync::new(dir.join("records"));
        locked(&dir, || retain(&dir, &HashSet::new())).unwrap();
        assert!(load(&dir, "shared-test").is_none());
        assert_blobs(&dir, &icon, true);
        drop(failure);
        locked(&dir, || collect(&dir)).unwrap();
        assert_blobs(&dir, &icon, false);
    }

    #[test]
    fn invalid_manifest_cleanup_must_sync_before_collecting_blobs() {
        let root = tempfile::tempdir().unwrap(); let dir = root.path().join("icons");
        let icon = asset("red");
        assert!(save(&dir, &icon));
        std::fs::write(dir.join("records/shared-test.json"), b"invalid").unwrap();
        let failure = FailSync::new(dir.join("records"));
        locked(&dir, || collect(&dir)).unwrap();
        assert!(!dir.join("records/shared-test.json").exists());
        assert_blobs(&dir, &icon, true);
        drop(failure);
        locked(&dir, || collect(&dir)).unwrap();
        assert_blobs(&dir, &icon, false);
    }

    #[test]
    fn cache_directory_sync_failure_does_not_start_operation() {
        let root = tempfile::tempdir().unwrap(); let dir = root.path().join("icons");
        for path in [dir.as_path(), root.path()] {
            let failure = FailSync::new(path.to_path_buf());
            assert!(locked(&dir, || panic!("operation must not run before cache directories are durable")).is_none());
            drop(failure);
        }
        assert_eq!(locked(&dir, || 7), Some(7));
    }

    #[test]
    fn transient_marker_never_publishes_a_definitive_missing_intermediate() {
        let root = tempfile::tempdir().unwrap(); let dir = root.path().join("icons");
        let icon = asset("red");
        assert!(save(&dir, &icon));
        let failure = FailSync::new(dir.join("records"));
        locked(&dir, || store_failure(&dir, "shared-test")).unwrap();
        assert_eq!(load(&dir, "shared-test").unwrap().0, None);
        assert!(failed(&dir, "shared-test"), "visible failed-sync manifest must retain transient status");
        assert_blobs(&dir, &icon, true);
        drop(failure);
        locked(&dir, || collect(&dir)).unwrap();
        assert!(failed(&dir, "shared-test"));
        assert_blobs(&dir, &icon, false);
    }

    #[test]
    fn failed_record_cleanup_aborts_blob_collection() {
        let root = tempfile::tempdir().unwrap(); let dir = root.path().join("icons");
        let icon = asset("red");
        assert!(save(&dir, &icon));
        std::fs::create_dir(dir.join("records/broken.json")).unwrap();
        assert!(locked(&dir, || remove(&dir, "shared-test")).unwrap());
        assert_blobs(&dir, &icon, true);
        std::fs::remove_dir(dir.join("records/broken.json")).unwrap();
        locked(&dir, || collect(&dir)).unwrap();
        assert_blobs(&dir, &icon, false);
    }
}
