use std::fs::{self, File};
use std::io::{self, Read, Write};
use std::path::Path;
use std::process::ExitCode;

use super::*;

const BUILD: &str = "noli-update-manifest build --version <version> --tag <tag> --assets <dir> --published-at <RFC3339> [--public-key <key>] [--qualification-target <key> --qualification-web <loopback-url>] --out <file>";
const VERIFY: &str = "noli-update-manifest verify --manifest <file> --assets <dir> --tag <tag> [--public-key <key>]";

pub fn main() -> ExitCode {
    match run(std::env::args().skip(1)) {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("noli-update-manifest: {error}");
            ExitCode::FAILURE
        }
    }
}

type CliResult<T> = Result<T, String>;

pub(super) fn run(mut args: impl Iterator<Item = String>) -> CliResult<()> {
    let Some(command) = args.next() else {
        return Err("expected `build` or `verify`; use --help for usage".into());
    };
    let (usage, required): (_, &[_]) = match command.as_str() {
        "--help" | "-h" => {
            println!("Usage:\n  {BUILD}\n  {VERIFY}");
            return Ok(());
        }
        "build" => (BUILD, &["--version", "--tag", "--assets", "--published-at", "--out"]),
        "verify" => (VERIFY, &["--manifest", "--assets", "--tag"]),
        _ => return Err("expected `build` or `verify`; use --help for usage".into()),
    };
    let mut opts = BTreeMap::new();
    while let Some(flag) = args.next() {
        if flag == "--help" || flag == "-h" {
            println!("Usage: {usage}");
            return Ok(());
        }
        let qualification = command == "build" && matches!(flag.as_str(), "--qualification-target" | "--qualification-web");
        if !qualification && flag != "--public-key" && !required.contains(&flag.as_str()) {
            return Err(format!("unexpected argument {flag:?}; use --help for usage"));
        }
        let value = args.next().filter(|v| !v.is_empty() && !v.starts_with("--"))
            .ok_or_else(|| format!("{flag} requires a value"))?;
        if opts.insert(flag.clone(), value).is_some() {
            return Err(format!("duplicate argument {flag}"));
        }
    }
    for flag in required {
        if !opts.contains_key(*flag) {
            return Err(format!("required argument {flag} is missing"));
        }
    }

    let tag = &opts["--tag"];
    let version = tag_version(tag).map_err(|e| e.to_string())?;
    let (feed, qualification_target) = build_scope(&opts)?;
    let assets = Path::new(&opts["--assets"]);
    let key = decode_public_key(opts.get("--public-key").map_or(PUBLIC_KEY, String::as_str))
        .map_err(|e| e.to_string())?;
    if command == "build" {
        if version.to_string() != opts["--version"] {
            return Err("--tag must be exactly v followed by --version".into());
        }
        let date = &opts["--published-at"];
        if !valid_publication_date(date) {
            return Err("--published-at must be an RFC3339 timestamp".into());
        }
        let manifest = build(&feed, tag, &version, date, assets, &key, qualification_target)?;
        write_manifest(Path::new(&opts["--out"]), &manifest)
    } else {
        let path = Path::new(&opts["--manifest"]);
        let bytes = read_bounded(path, MAX_MANIFEST_BYTES)?;
        let manifest = parse_manifest(&bytes, tag, &version).map_err(|e| file_error(path, e))?;
        verify(&feed, tag, &version, &manifest, assets, &key)
    }
}

fn build_scope(opts: &BTreeMap<String, String>) -> CliResult<(Feed, Option<Target>)> {
    let mut feed = Feed::official();
    let target = match (opts.get("--qualification-target"), opts.get("--qualification-web")) {
        (None, None) => None,
        (Some(target), Some(web)) => {
            let key = opts.get("--public-key").ok_or("Qualification requires an explicit throwaway --public-key")?;
            let unwrapped = |value: &str| STANDARD.decode(value).ok().and_then(|bytes| String::from_utf8(bytes).ok());
            let (key, production) = (unwrapped(key), unwrapped(PUBLIC_KEY));
            if key.as_deref().and_then(|key| key.lines().nth(1)).zip(production.as_deref().and_then(|key| key.lines().nth(1)))
                .is_some_and(|(key, production)| key.trim() == production.trim()) {
                return Err("Qualification may not use the production public key".into());
            }
            let url = url::Url::parse(web).map_err(|_| "Invalid qualification web URL")?;
            if !matches!(url.scheme(), "http" | "https") || url.host_str() != Some("127.0.0.1") || !url.username().is_empty()
                || url.password().is_some() || url.query().is_some() || url.fragment().is_some() {
                return Err("Qualification requires a loopback HTTP(S) web base".into());
            }
            feed.web_base = url.as_str().trim_end_matches('/').into();
            Some(Target::from_key(target).filter(|target| target.self_install_enabled()).ok_or("Unsupported qualification target")?)
        }
        _ => return Err("--qualification-target and --qualification-web are required together".into()),
    };
    Ok((feed, target))
}

fn build(feed: &Feed, tag: &str, version: &Version, date: &str, directory: &Path, key: &PublicKey, qualification_target: Option<Target>) -> CliResult<Manifest> {
    let enabled = |target: Target| qualification_target.map_or_else(|| target.self_install_enabled(), |chosen| target == chosen);
    let names = Target::ALL.map(|target| target.asset_name(version));
    let mut present = [false; Target::ALL.len()];
    for entry in fs::read_dir(directory).map_err(|e| file_error(directory, e))? {
        let entry = entry.map_err(|e| file_error(directory, e))?;
        let filename = entry.file_name();
        let Some(name) = filename.to_str() else { continue };
        if let Some(index) = names.iter().position(|expected| expected == name) {
            if std::mem::replace(&mut present[index], true) {
                return Err(format!("duplicate target payload {name}"));
            }
        } else if name.starts_with("Noli_") && Target::ALL.iter().any(|target| name.ends_with(target.asset_suffix())) {
            return Err(format!("updater payload {name} does not match --version {version}"));
        }
    }
    let mut platforms = BTreeMap::new();
    for ((target, name), exists) in Target::ALL.into_iter().zip(names).zip(present) {
        if !exists {
            if enabled(target) {
                return Err(format!("missing enabled updater payload {name}"));
            }
            continue;
        }
        let signature_path = directory.join(format!("{name}.sig"));
        let wrapped = read_bounded(&signature_path, MAX_MANIFEST_BYTES)?;
        let signature = String::from_utf8(wrapped).map_err(|e| file_error(&signature_path, e))?;
        let signed = decode_signature(&signature).map_err(|e| file_error(&signature_path, e))?;
        let path = directory.join(&name);
        let (size, digest) = inspect_payload(&path, target, key, &signed, version, &name, None)?;
        if enabled(target) {
            platforms.insert(target.key().to_owned(), Platform {
                url: feed.asset_url(tag, &name), signature, name, size, sha256: hex::encode(digest),
            });
        }
    }
    Ok(Manifest {
        version: version.to_string(), notes: feed.release_url(tag), pub_date: date.to_owned(), platforms,
        noli: Binding { schema: SCHEMA, repository: REPOSITORY.to_owned(), tag: tag.to_owned(), channel: "stable".into() },
    })
}

fn verify(feed: &Feed, tag: &str, version: &Version, manifest: &Manifest, directory: &Path, key: &PublicKey) -> CliResult<()> {
    let enabled = Target::ALL.into_iter().filter(|target| target.self_install_enabled());
    if manifest.platforms.len() != enabled.clone().count() {
        return Err("manifest must contain exactly the enabled updater targets".into());
    }
    for target in enabled {
        let platform = manifest.platforms.get(target.key())
            .ok_or_else(|| format!("manifest is missing enabled updater target {}", target.key()))?;
        check_platform(feed, tag, version, target, platform).map_err(|e| format!("{}: {e}", target.key()))?;
        let path = directory.join(&platform.name);
        let signature = decode_signature(&platform.signature).map_err(|e| file_error(&path, e))?;
        inspect_payload(&path, target, key, &signature, version, &platform.name, Some(platform))?;
    }
    Ok(())
}

/// Check the package prefix and byte limits, hashing and verifying the Tauri (prehashed) minisign
/// signature in one pass. In build mode, the hash and byte count become the manifest claims.
fn inspect_payload(path: &Path, target: Target, key: &PublicKey, signature: &Signature, version: &Version, name: &str, expected: Option<&Platform>) -> CliResult<(u64, [u8; 32])> {
    let context = |error: &dyn std::fmt::Display| file_error(path, error);
    let mut file = noli_platform::fs::open(path).map_err(|e| context(&e))?;
    let metadata = file.metadata().map_err(|e| context(&e))?;
    if !metadata.is_file() {
        return Err(context(&"not a regular payload file"));
    }
    if metadata.len() > MAX_PAYLOAD_BYTES {
        return Err(context(&DiscoveryError::PayloadTooLarge));
    }
    if expected.is_some_and(|platform| metadata.len() != platform.size) {
        return Err(context(&VerifyError::SizeMismatch));
    }

    let mut prefix = [0; 64];
    file.read_exact(&mut prefix).map_err(|e| {
        if e.kind() == io::ErrorKind::UnexpectedEof {
            context(&PackageError::Truncated)
        } else {
            context(&e)
        }
    })?;
    check_package(&prefix, target).map_err(|e| context(&e))?;

    let mut verifier = key.verify_stream(signature).map_err(|e| context(&e))?;
    verifier.update(&prefix);
    let mut sha = Sha256::new_with_prefix(prefix);
    let mut size = prefix.len() as u64;
    let mut chunk = [0; 64 * 1024];
    loop {
        let len = file.read(&mut chunk).map_err(|e| context(&e))?;
        if len == 0 { break; }
        size += len as u64;
        if size > MAX_PAYLOAD_BYTES {
            return Err(context(&DiscoveryError::PayloadTooLarge));
        }
        let bytes = &chunk[..len];
        sha.update(bytes);
        verifier.update(bytes);
    }
    let digest: [u8; 32] = sha.finalize().into();
    if let Some(platform) = expected {
        if size != platform.size {
            return Err(context(&VerifyError::SizeMismatch));
        }
        let mut claimed_digest = [0; 32];
        hex::decode_to_slice(&platform.sha256, &mut claimed_digest).map_err(|e| context(&e))?;
        if digest != claimed_digest {
            return Err(context(&VerifyError::DigestMismatch));
        }
    }
    verifier.finalize().map_err(|_| context(&VerifyError::Signature))?;
    check_signed_binding(signature, name, version).map_err(|e| context(&e))?;
    Ok((size, digest))
}

fn read_bounded(path: &Path, max: u64) -> CliResult<Vec<u8>> {
    let file = noli_platform::fs::open(path).map_err(|e| file_error(path, e))?;
    let mut bytes = Vec::new();
    file.take(max + 1).read_to_end(&mut bytes).map_err(|e| file_error(path, e))?;
    if bytes.len() as u64 > max {
        return Err(file_error(path, "file exceeds the metadata size limit"));
    }
    Ok(bytes)
}

fn write_manifest(path: &Path, manifest: &Manifest) -> CliResult<()> {
    let mut json = serde_json::to_vec_pretty(manifest).map_err(|e| file_error(path, e))?;
    json.push(b'\n');
    if json.len() as u64 > MAX_MANIFEST_BYTES {
        return Err(file_error(path, DiscoveryError::ManifestTooLarge));
    }
    let mut file = File::create(path).map_err(|e| file_error(path, e))?;
    file.write_all(&json).map_err(|e| file_error(path, e))
}

fn file_error(path: &Path, error: impl std::fmt::Display) -> String {
    format!("{}: {error}", path.display())
}
