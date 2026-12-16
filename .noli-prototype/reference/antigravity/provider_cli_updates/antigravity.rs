//! The official Antigravity updater publishes a platform manifest and a raw payload.
use super::*;

const MANIFESTS: &str = "https://antigravity-cli-auto-updater-974169037036.us-central1.run.app/manifests";
const PAYLOADS: &str = "https://storage.googleapis.com/antigravity-public/antigravity-cli/";

pub(super) fn manifest_url(platform: &Platform) -> String { format!("{MANIFESTS}/{}.json", platform.suffix) }

pub(super) fn compare(left: &str, right: &str) -> std::cmp::Ordering {
    left.split('.').map(|n| { let n = n.trim_start_matches('0'); (n.len(), n) })
        .cmp(right.split('.').map(|n| { let n = n.trim_start_matches('0'); (n.len(), n) }))
}

pub(super) fn validate(version: &str, url: &str, sha512: &str, platform: &Platform) -> Result<[u8; 64]> {
    if version.len() > 128 || !version.contains('.') || version.split('.').any(|part| part.is_empty() || !part.bytes().all(|b| b.is_ascii_digit())) {
        return Err("Invalid Antigravity release version".into());
    }
    let extension = if platform.os == "win32" { ".exe" } else { ".tar.gz" };
    let payload = url.strip_prefix(PAYLOADS).ok_or("Antigravity payload is outside its official storage path")?;
    let parsed = reqwest::Url::parse(url).map_err(|_| "Invalid Antigravity payload URL")?;
    if parsed.as_str() != url || parsed.query().is_some() || parsed.fragment().is_some()
        || !payload.ends_with(extension) || parsed.path_segments().is_none_or(|segments| segments.skip(2).any(|part| part.is_empty())) {
        return Err("Invalid Antigravity payload URL".into());
    }
    if sha512.len() != 128 || !sha512.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f')) {
        return Err("Invalid Antigravity SHA-512 integrity".into());
    }
    let mut digest = [0; 64];
    for (byte, digits) in digest.iter_mut().zip(sha512.as_bytes().chunks_exact(2)) {
        let digit = |b| if b <= b'9' { b - b'0' } else { b - b'a' + 10 };
        *byte = (digit(digits[0]) << 4) | digit(digits[1]);
    }
    Ok(digest)
}

pub(super) fn release(manifest_url: String, platform: &Platform, manifest: &Value) -> Result<Release> {
    let version = manifest["version"].as_str().ok_or("Missing Antigravity version")?;
    let url = manifest["url"].as_str().ok_or("Missing Antigravity payload URL")?;
    let sha512 = manifest["sha512"].as_str().ok_or("Missing Antigravity SHA-512 integrity")?;
    let digest = validate(version, url, sha512, platform)?;
    Ok(Release { version: version.into(), wrapper_integrity: String::new(), native_package: String::new(), native_version: String::new(),
        tarball: url.into(), integrity: sha512.into(), digest, manifest_url: Some(manifest_url), executable: Kind::Antigravity.executable().into(), sdk: None })
}

pub(super) fn extract(payload: &Path, directory: &Path, cancel: &CancellationToken) -> Result<()> {
    cancelled(cancel)?;
    create_private_dir(directory).map_err(|_| "Cannot create Antigravity release directory")?;
    let destination = directory.join(Kind::Antigravity.executable());
    #[cfg(windows)]
    {
        let size = regular_metadata(payload)?.len();
        if size == 0 || size > ARCHIVE_LIMIT { return Err("Invalid Antigravity executable size".into()); }
        std::fs::rename(payload, destination).map_err(|_| "Cannot stage Antigravity executable".into())
    }
    #[cfg(not(windows))]
    {
        let input = noli_platform::fs::open_no_follow(payload).map_err(|_| "Cannot open verified Antigravity archive")?;
        let mut archive = tar::Archive::new(flate2::read::MultiGzDecoder::new(input).take(TREE_LIMIT + 1));
        archive.set_ignore_zeros(true);
        let mut entries = archive.entries().map_err(|_| "Cannot read Antigravity archive")?.raw(true);
        let mut entry = entries.next().ok_or("Antigravity archive is missing its executable")?.map_err(|_| "Invalid Antigravity archive entry")?;
        let name = entry.path().map_err(|_| "Invalid Antigravity archive path")?;
        if safe_relative(name.to_str().ok_or("Non-UTF-8 Antigravity archive path")?)? != Path::new("antigravity")
            || !entry.header().entry_type().is_file() || entry.size() == 0 || entry.size() > FILE_LIMIT {
            return Err("Antigravity archive must contain exactly one regular executable".into());
        }
        write_entry(&mut entry, &destination, true, &mut vec![0; 64 * 1024], cancel)?;
        if entries.next().is_some() || archive.into_inner().limit() == 0 {
            return Err("Antigravity archive contains extra entries or invalid trailing data".into());
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn antigravity_manifest_requires_official_exact_payload_identity() {
        for (os, arch, musl, name) in [
            ("linux", "x86_64", false, "linux_amd64"), ("linux", "aarch64", false, "linux_arm64"),
            ("linux", "x86_64", true, "linux_amd64_musl"), ("linux", "aarch64", true, "linux_arm64_musl"),
            ("macos", "x86_64", false, "darwin_amd64"), ("macos", "aarch64", false, "darwin_arm64"),
            ("windows", "x86_64", false, "windows_amd64"), ("windows", "aarch64", false, "windows_arm64"),
        ] {
            let target = platform_for(Kind::Antigravity, os, arch, musl).unwrap();
            let manifest_url = manifest_url(&target);
            assert_eq!(manifest_url, format!("{MANIFESTS}/{name}.json"));
            let (extension, wrong_extension) = if os == "windows" { ("exe", "tar.gz") } else { ("tar.gz", "exe") };
            let url = format!("{PAYLOADS}build/{name}/antigravity.{extension}");
            let manifest = json!({"version":"1.5.28", "url":url, "sha512":"ab".repeat(64)});
            let pinned = release(manifest_url.clone(), &target, &manifest).unwrap();
            assert_eq!(pinned.digest, [0xab; 64]);
            assert!(pinned.sdk.is_none());
            let mut changed_payload = pinned.clone();
            changed_payload.tarball = format!("{PAYLOADS}new/{name}/antigravity.{extension}");
            assert_ne!(pinned.offer(Kind::Antigravity).id, changed_payload.offer(Kind::Antigravity).id);

            for (field, invalid) in [
                ("url", url.replace("storage.googleapis.com", "others.example")),
                ("url", url.replace("storage.googleapis.com", "name@storage.googleapis.com")),
                ("url", url.replace("https://", "http://")),
                ("url", format!("{url}?ignored=.tar.gz")),
                ("url", format!("{url}#ignored")),
                ("url", format!("{PAYLOADS}../antigravity.{extension}")),
                ("url", format!("{PAYLOADS}build/{name}/antigravity.{wrong_extension}")),
                ("sha512", "0".repeat(127)), ("sha512", "AB".repeat(64)),
                ("version", "1.5.beta".into()), ("version", "1..28".into()),
            ] {
                let mut bad = manifest.clone();
                bad[field] = json!(invalid);
                assert!(release(manifest_url.clone(), &target, &bad).is_err(), "{field}: {bad}");
            }
        }
        assert!(compare("1.10.0", "1.9.3").is_gt());
    }

    #[cfg(unix)]
    #[test]
    fn antigravity_archive_rejects_extra_entries_links_and_unsafe_names() {
        let root = tempfile::tempdir().unwrap();
        let files = |entries: &[(&str, tar::EntryType)]| {
            let mut tar = tar::Builder::new(flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::fast()));
            for (name, kind) in entries {
                let mut header = tar::Header::new_gnu();
                let data = if kind.is_file() { &b"executable"[..] } else { &[] };
                header.as_old_mut().name[..name.len()].copy_from_slice(name.as_bytes());
                header.set_entry_type(*kind);
                if kind.is_symlink() || kind.is_hard_link() { header.set_link_name("target").unwrap(); }
                header.set_mode(0o600);
                header.set_size(data.len() as u64);
                header.set_cksum();
                tar.append(&header, data).unwrap();
            }
            tar.into_inner().unwrap().finish().unwrap()
        };
        use tar::EntryType::{Link, Regular, Symlink};
        let valid = files(&[("antigravity", Regular)]);
        let archive = root.path().join("input.tar.gz");
        std::fs::write(&archive, &valid).unwrap();
        let token = CancellationToken::new();
        let directory = root.path().join("valid");
        extract(&archive, &directory, &token).unwrap();
        assert_eq!(std::fs::read(directory.join("antigravity")).unwrap(), b"executable");
        assert!(executable_stamp(&directory.join("antigravity")).is_ok());
        for (index, invalid) in [
            files(&[("antigravity", Regular), ("extra", Regular)]),
            files(&[("antigravity", Symlink)]), files(&[("antigravity", Link)]),
            files(&[("../antigravity", Regular)]), files(&[("/antigravity", Regular)]),
            [valid.clone(), valid].concat(),
        ].into_iter().enumerate() {
            std::fs::write(&archive, invalid).unwrap();
            assert!(extract(&archive, &root.path().join(index.to_string()), &token).is_err(), "accepted invalid archive {index}");
        }
    }
}

#[cfg(all(test, windows))]
#[test]
fn antigravity_windows_payload_is_staged_as_the_raw_executable() {
    let root = tempfile::tempdir().unwrap();
    let payload = root.path().join("payload");
    let directory = root.path().join("package");
    let token = CancellationToken::new();
    std::fs::write(&payload, []).unwrap();
    assert!(extract(&payload, &directory, &token).is_err());
    std::fs::write(&payload, b"raw executable").unwrap();
    extract(&payload, &directory, &token).unwrap();
    assert!(!payload.exists());
    assert_eq!(std::fs::read(directory.join("antigravity.exe")).unwrap(), b"raw executable");
}
