//! User-triggered upstream stable omp-noli releases, resolved without REST quota.
//! Installed identity is exact; candidate protocol validation still fails closed.
use std::collections::HashMap;
use std::io::Read;
use noli_platform::fs::Stamp;
use std::path::{Component, Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use noli_ui_api as ui;
use semver::Version;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use sha2::{Digest, Sha256};

use crate::release_http::{ReleaseError, Releases};
use crate::runtime::{Result, Runtime};

const REPOSITORY: &str = "https://github.com/MelonSmasher/omp-noli";
/// Commit archives from codeload; unlike the REST tarball endpoint they use no API quota.
const ARCHIVES: &str = "https://codeload.github.com/MelonSmasher/omp-noli/tar.gz";
/// The bridge version unit-test fixtures select.
#[cfg(test)]
pub(crate) const FIXTURE_VERSION: &str = "0.1.0";
const LIMIT: usize = 16 * 1024 * 1024;
/// Native plugin JSON/lock files are small; reject anything above 1 MiB.
const REGISTRY_LIMIT: u64 = 1024 * 1024;
const CAPABILITIES: &[&str] = &[
    "gateway.request.register",
    "gateway.native.provenance",
    "agents.list",
    "agents.list.persisted",
    "agents.output",
    "agents.steer",
    "agents.followUp",
    "agents.turn",
    "agents.kill.live",
    "agents.kill.parked",
    "definitions.list",
    "work.get",
    "work.cancel",
];
/// These policies are advertised after hostTools opt-in.
const HOST_CAPABILITIES: &[&str] = &["host.forge_read", "host.forge_write", "host.forge_watch"];
const TELEMETRY: &[(&str, &str)] = &[
    ("model", "string"),
    ("effort", "string"),
    ("requests", "number"),
    ("contextTokens", "number"),
    ("contextWindow", "number"),
    ("inputTokens", "number"),
    ("outputTokens", "number"),
    ("sessionCost", "number"),
    ("tokensPerSecond", "number"),
];
type UpdateResult<T, E = String> = std::result::Result<T, E>;

fn tag_version(tag: &str) -> UpdateResult<Version> {
    stable_version(tag.strip_prefix('v').unwrap_or(tag))
}
fn stable_version(text: &str) -> UpdateResult<Version> {
    let version = Version::parse(text).map_err(|_| "Invalid stable bridge version")?;
    if !version.pre.is_empty() || !version.build.is_empty() {
        return Err("Invalid stable bridge version".into());
    }
    Ok(version)
}
#[derive(Debug, Clone, Serialize, Deserialize)]
pub(crate) struct Active {
    pub(crate) version: String,
    pub(crate) commit: String,
}
impl Active {
    pub(crate) fn directory(&self, data: &Path) -> UpdateResult<PathBuf> {
        stable_version(&self.version)?;
        if self.commit.len() != 40 || !self.commit.bytes().all(|byte| byte.is_ascii_hexdigit()) {
            return Err("Invalid installed bridge commit".into());
        }
        Ok(data
            .join("bridge-releases")
            .join(format!("{}-{}", self.version, self.commit)))
    }
}
#[cfg(test)]
fn active(data: &Path) -> Option<(Active, PathBuf)> {
    let pair = crate::managed_omp::ManagedRuntime::new(data)
        .selection()
        .ok();
    let selected: Active = match pair {
        Some(pair) => Active {
            version: pair.bridge_version,
            commit: pair.bridge_commit,
        },
        None => {
            serde_json::from_slice(&std::fs::read(data.join("bridge-active.json")).ok()?).ok()?
        }
    };
    let directory = selected.directory(data).ok()?;
    validate_directory(&directory, &selected.version).ok()?;
    Some((selected, directory))
}
#[cfg(test)]
/// Read-only; never creates a local substitute for an unavailable release.
pub(crate) fn selected_directory(data: &Path) -> UpdateResult<PathBuf> {
    active(data).map(|(_, path)| path).ok_or_else(|| "No compatible downloaded omp-noli release is selected. Connect to GitHub and rescan; this Noli build requires protocol 1 and gateway.request.register.".to_owned())
}
#[cfg(test)]
fn cached(data: &Path) -> Option<(Active, PathBuf)> {
    if let Some(selected) = active(data) {
        return Some(selected);
    }
    let mut candidates = Vec::new();
    for entry in std::fs::read_dir(data.join("bridge-releases"))
        .ok()?
        .flatten()
    {
        let name = entry.file_name();
        let Some((version, commit)) = name.to_str().and_then(|name| name.rsplit_once('-')) else {
            continue;
        };
        let selected = Active {
            version: version.into(),
            commit: commit.into(),
        };
        let Ok(directory) = selected.directory(data) else {
            continue;
        };
        if validate_directory(&directory, version).is_ok() {
            candidates.push((stable_version(version).ok()?, selected, directory));
        }
    }
    candidates.sort_by(|a, b| b.0.cmp(&a.0));
    candidates
        .into_iter()
        .next()
        .map(|(_, selected, directory)| (selected, directory))
}
fn safe_relative(text: &str) -> UpdateResult<PathBuf> {
    let text = text.strip_prefix("./").unwrap_or(text);
    let path = Path::new(text);
    if text.is_empty()
        || text.contains('\\')
        || text.contains(':')
        || path.components().count() > 128
        || path
            .components()
            .any(|part| !matches!(part, Component::Normal(_)))
    {
        return Err("Unsafe bridge package path".into());
    }
    Ok(path.to_owned())
}
/// Identity of one filesystem entry. An in-place rewrite, replacement or
/// rename changes the inode or ctime even when size and mtime are restored.
pub(crate) type Fingerprint = [u8; 32];
pub(crate) fn hash_identity(hasher: &mut Sha256, path: &Path, metadata: &std::fs::Metadata) {
    let bytes = path.as_os_str().as_encoded_bytes();
    hasher.update((bytes.len() as u64).to_le_bytes());
    hasher.update(bytes);
    // The permission bits on Unix; the attribute flags on Windows.
    #[cfg(unix)]
    let (stamp, mode) = (Stamp::from_metadata(metadata), u64::from(std::os::unix::fs::MetadataExt::mode(metadata)));
    #[cfg(windows)]
    let (stamp, mode) = match Stamp::of_path(path, false) {
        Ok(stamp) => (stamp, u64::from(std::os::windows::fs::MetadataExt::file_attributes(metadata))),
        Err(_) => {
            // Unreadable now: never equal to a readable identity.
            hasher.update(b"unreadable");
            return;
        }
    };
    for value in [
        stamp.id.device,
        stamp.id.inode,
        mode,
        metadata.len(),
        stamp.modified.0.cast_unsigned(),
        stamp.modified.1.cast_unsigned(),
        stamp.changed.0.cast_unsigned(),
        stamp.changed.1.cast_unsigned(),
    ] {
        hasher.update(value.to_le_bytes());
    }
}
fn validate_tree(
    directory: &Path,
    total: &mut u64,
    entries: &mut usize,
    depth: usize,
    hasher: &mut Sha256,
) -> UpdateResult<()> {
    let metadata =
        std::fs::symlink_metadata(directory).map_err(|_| "Could not read bridge package")?;
    *entries += 1;
    if depth > 128
        || *entries > 8192
        || metadata.file_type().is_symlink()
        || (!metadata.is_file() && !metadata.is_dir())
    {
        return Err("Bridge package contains unsafe files or too many entries".into());
    }
    hash_identity(hasher, directory, &metadata);
    if metadata.is_file() {
        *total = total
            .checked_add(metadata.len())
            .ok_or("Bridge package is too large")?;
        if *total > LIMIT as u64 {
            return Err("Bridge package is too large".into());
        }
    } else {
        for entry in std::fs::read_dir(directory).map_err(|_| "Could not read bridge package")? {
            validate_tree(
                &entry.map_err(|_| "Could not read bridge package")?.path(),
                total,
                entries,
                depth + 1,
                hasher,
            )?;
        }
    }
    Ok(())
}
/// Opt-in profiler counters; never compiled into production builds.
#[cfg(test)]
pub(crate) static TREE_WALKS: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
#[cfg(test)]
pub(crate) static SCHEMA_PARSES: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
/// Enforces entry, size, depth and link limits and returns the tree identity:
/// every entry's path and inode metadata plus the manifest and protocol bytes
/// whose parsing a matching identity lets callers skip.
fn walk(directory: &Path) -> UpdateResult<Fingerprint> {
    #[cfg(test)]
    TREE_WALKS.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
    let mut hasher = Sha256::new();
    validate_tree(directory, &mut 0, &mut 0, 0, &mut hasher)?;
    for name in ["package.json", "protocol/noli-bridge.schema.json"] {
        // Missing files change the walked identity and fail full validation.
        let bytes = noli_platform::fs::read(directory.join(name)).unwrap_or_default();
        hasher.update((bytes.len() as u64).to_le_bytes());
        hasher.update(&bytes);
    }
    Ok(hasher.finalize().into())
}
pub(crate) fn validate_directory(directory: &Path, expected: &str) -> UpdateResult<Fingerprint> {
    stable_version(expected)?;
    let fingerprint = walk(directory)?;
    validate_contents(directory, expected)?;
    Ok(fingerprint)
}
fn validate_contents(directory: &Path, expected: &str) -> UpdateResult<()> {
    let manifest: Value = serde_json::from_slice(
        &noli_platform::fs::read(directory.join("package.json"))
            .map_err(|_| "Could not read bridge manifest")?,
    )
    .map_err(|_| "Invalid bridge manifest")?;
    if manifest["name"] != "omp-noli" || manifest["version"] != expected {
        return Err("Bridge manifest does not match the advertised release".into());
    }
    let extensions = manifest["omp"]["extensions"]
        .as_array()
        .filter(|items| !items.is_empty())
        .ok_or("Bridge manifest has no OMP extensions")?;
    for extension in extensions {
        let file = safe_relative(extension.as_str().ok_or("Invalid OMP extension path")?)?;
        if !directory.join(file).is_file() {
            return Err("Bridge manifest points to a missing OMP extension".into());
        }
    }
    for name in ["dependencies", "optionalDependencies"] {
        if manifest
            .get(name)
            .is_some_and(|value| !value.as_object().is_some_and(|map| map.is_empty()))
        {
            return Err("This bridge release needs unsupported runtime dependencies".into());
        }
    }
    for hook in [
        "preinstall",
        "install",
        "postinstall",
        "prepare",
        "prepublish",
        "prepublishOnly",
    ] {
        if manifest["scripts"].get(hook).is_some() {
            return Err("Bridge release contains unsupported installation hooks".into());
        }
    }
    #[cfg(test)]
    SCHEMA_PARSES.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
    let schema: Value = serde_json::from_slice(
        &noli_platform::fs::read(directory.join("protocol/noli-bridge.schema.json"))
            .map_err(|_| "Could not read bridge protocol")?,
    )
    .map_err(|_| "Invalid bridge protocol schema")?;
    validate_contract(&schema)
}
/// Inputs that a confirmed native bridge registration depends on. Equality
/// with the identity recorded right after OMP confirmed the registration
/// means `plugin install/list/enable` would observe the same state.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Registration {
    /// Paired runtime selection (executable, bridge pair and state generation).
    selection: String,
    directory: PathBuf,
    bridge: Fingerprint,
    /// Authoritative Noli settings revision: profile source/overlays.
    settings: noli_ui_api::Cursor,
    /// Native plugin registry files, bridge link and project overrides.
    plugins: Fingerprint,
}
/// Successfully validated immutable bridge releases and confirmed per-profile
/// registrations. Failures are never recorded; any failure forgets the entry.
#[derive(Debug, Default)]
pub(crate) struct BridgeCache {
    releases: parking_lot::Mutex<HashMap<PathBuf, (String, Fingerprint)>>,
    registrations: parking_lot::Mutex<HashMap<String, Registration>>,
}
impl BridgeCache {
    /// Every call re-walks the tree (link, special-file, entry and size limits);
    /// the manifest and protocol contract are parsed again only when the tree
    /// identity differs from the last successful validation.
    pub(crate) fn validate(&self, directory: &Path, expected: &str) -> UpdateResult<Fingerprint> {
        let checked = (|| {
            stable_version(expected)?;
            let fingerprint = walk(directory)?;
            if self.releases.lock().get(directory).is_some_and(|(version, known)| version == expected && *known == fingerprint) {
                return Ok((fingerprint, true));
            }
            validate_contents(directory, expected)?;
            // Never record a tree replaced while its contents were being read.
            Ok((fingerprint, walk(directory)? == fingerprint))
        })();
        let mut releases = self.releases.lock();
        match checked {
            Ok((fingerprint, true)) => {
                releases.insert(directory.to_owned(), (expected.to_owned(), fingerprint));
                Ok(fingerprint)
            }
            Ok((fingerprint, false)) => {
                releases.remove(directory);
                Ok(fingerprint)
            }
            Err(error) => {
                releases.remove(directory);
                Err(error)
            }
        }
    }
    fn registered(&self, profile: &str, observed: &Registration) -> bool {
        self.registrations.lock().get(profile) == Some(observed)
    }
    fn forget(&self, profile: &str) {
        self.registrations.lock().remove(profile);
    }
    fn record(&self, profile: &str, registration: Registration) {
        self.registrations.lock().insert(profile.to_owned(), registration);
    }
}
/// Identity of the native state read by `plugin list`: the profile plugin
/// manifest, runtime lock, marketplace registry, `omp-noli` link and the
/// command working directory's project overrides.
fn registry_identity(plugins: &Path, cwd: &Path) -> UpdateResult<Fingerprint> {
    let mut hasher = Sha256::new();
    for file in [
        plugins.join("package.json"),
        plugins.join("omp-plugins.lock.json"),
        plugins.join("installed_plugins.json"),
        cwd.join(".omp/plugin-overrides.json"),
    ] {
        hash_identity_bytes(&mut hasher, &file)?;
    }
    let link = plugins.join("node_modules/omp-noli");
    hasher.update(link.as_os_str().as_encoded_bytes());
    match std::fs::symlink_metadata(&link) {
        Ok(metadata) => {
            hash_identity(&mut hasher, &link, &metadata);
            if metadata.file_type().is_symlink() {
                let target = std::fs::read_link(&link)
                    .map_err(|error| format!("Could not read native bridge link: {error}"))?;
                hasher.update(target.as_os_str().as_encoded_bytes());
            } else if !metadata.is_dir() {
                return Err("Native bridge link is not a directory or symlink".into());
            }
        }
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => hasher.update(b"missing"),
        Err(error) => return Err(format!("Could not inspect native bridge link: {error}")),
    }
    Ok(hasher.finalize().into())
}
fn hash_identity_bytes(hasher: &mut Sha256, file: &Path) -> UpdateResult<()> {
    hasher.update(file.as_os_str().as_encoded_bytes());
    // Opening nonblocking avoids waiting for a FIFO writer. NOFOLLOW rejects
    // symlinks atomically, including replacement races after a metadata check.
    let reader = match noli_platform::fs::open_no_follow(file) {
        Ok(reader) => reader,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            hasher.update(b"missing");
            return Ok(());
        }
        Err(error) => return Err(format!("Could not open native registry {}: {error}", file.display())),
    };
    let metadata = reader.metadata()
        .map_err(|error| format!("Could not inspect native registry {}: {error}", file.display()))?;
    if !metadata.is_file() {
        return Err(format!("Native registry {} is not a regular file", file.display()));
    }
    if metadata.len() > REGISTRY_LIMIT {
        return Err(format!("Native registry {} exceeds the 1 MiB limit", file.display()));
    }
    // Unchanged files (same inode, size, mtime and ctime; any write changes
    // ctime) reuse their digest, so a launch's cache-hit check reads no contents.
    type Identity = Stamp;
    type DigestCache = HashMap<PathBuf, (Identity, u64, [u8; 32])>;
    static DIGESTS: std::sync::LazyLock<parking_lot::Mutex<DigestCache>> = std::sync::LazyLock::new(Default::default);
    let identity: Identity = Stamp::of_with_metadata(&reader, &metadata)
        .map_err(|error| format!("Could not inspect native registry {}: {error}", file.display()))?;
    if let Some((_, size, digest)) = DIGESTS.lock().get(file).filter(|(known, _, _)| *known == identity) {
        hasher.update(size.to_le_bytes());
        hasher.update(digest);
        return Ok(());
    }
    // Also bound growth after metadata was captured; never allocate from its size.
    let mut reader = reader.take(REGISTRY_LIMIT + 1);
    let mut bytes = [0_u8; 8192];
    let mut size = 0_u64;
    let mut contents = Sha256::new();
    loop {
        let count = reader.read(&mut bytes)
            .map_err(|error| format!("Could not read native registry {}: {error}", file.display()))?;
        if count == 0 { break; }
        size += count as u64;
        if size > REGISTRY_LIMIT {
            return Err(format!("Native registry {} exceeds the 1 MiB limit", file.display()));
        }
        contents.update(&bytes[..count]);
    }
    hasher.update(size.to_le_bytes());
    let digest: [u8; 32] = contents.finalize().into();
    hasher.update(digest);
    // Remember the digest only if the file did not change while it was read.
    if Stamp::of(reader.get_ref()).is_ok_and(|after| after == identity) {
        DIGESTS.lock().insert(file.to_owned(), (identity, size, digest));
    }
    Ok(())
}
fn resolve<'a>(root: &'a Value, mut schema: &'a Value) -> UpdateResult<&'a Value> {
    for _ in 0..32 {
        let Some(reference) = schema.get("$ref").and_then(Value::as_str) else {
            return Ok(schema);
        };
        let pointer = reference
            .strip_prefix('#')
            .filter(|pointer| pointer.starts_with('/'))
            .ok_or("Bridge schema has an unsupported reference")?;
        schema = root
            .pointer(pointer)
            .ok_or("Bridge schema has a missing reference")?;
    }
    Err("Bridge schema has a cyclic reference".into())
}
fn has_type(root: &Value, schema: &Value, expected: &str) -> bool {
    has_type_depth(root, schema, expected, 0)
}

fn has_type_depth(root: &Value, schema: &Value, expected: &str, depth: usize) -> bool {
    if depth >= 32 {
        return false;
    }
    let Ok(schema) = resolve(root, schema) else {
        return false;
    };
    let kind = &schema["type"];
    let matches = |kind: &Value| {
        kind.as_str() == Some(expected)
            || (expected == "number" && kind.as_str() == Some("integer"))
    };
    matches(kind)
        || kind
            .as_array()
            .is_some_and(|kinds| kinds.iter().any(matches))
        || schema["const"]
            .as_str()
            .is_some_and(|_| expected == "string")
        || schema["const"]
            .as_bool()
            .is_some_and(|_| expected == "boolean")
        || schema["enum"].as_array().is_some_and(|values| {
            !values.is_empty()
                && values.iter().all(|value| value.is_string())
                && expected == "string"
        })
        || schema["anyOf"]
            .as_array()
            .or_else(|| schema["oneOf"].as_array())
            .is_some_and(|branches| {
                branches
                    .iter()
                    .any(|branch| has_type_depth(root, branch, expected, depth + 1))
            })
}
fn object_fields<'a>(
    root: &'a Value,
    schema: &'a Value,
    fields: &[&str],
) -> UpdateResult<&'a Value> {
    let schema = resolve(root, schema)?;
    if !has_type(root, schema, "object") {
        return Err("Expected bridge protocol object".into());
    }
    for name in fields {
        if schema["properties"].get(*name).is_none()
            || !schema["required"]
                .as_array()
                .is_some_and(|required| required.iter().any(|value| value.as_str() == Some(*name)))
        {
            return Err(format!("Missing bridge protocol field: {name}"));
        }
    }
    Ok(schema)
}
/// Check only Noli's consumed structure, not an upstream source layout or snapshot.
fn validate_contract(root: &Value) -> UpdateResult<()> {
    let check = (|| {
        let requirements: Value = serde_json::from_str(include_str!("bridge-public.schema.json"))
            .map_err(|_| "Invalid Noli consumer requirements")?;
        for (name, fields) in requirements["objects"]
            .as_object()
            .ok_or("Invalid Noli required objects")?
        {
            let fields = fields.as_object().ok_or("Invalid Noli required fields")?;
            let names: Vec<_> = fields.keys().map(String::as_str).collect();
            let object = object_fields(root, &root["$defs"][name], &names)?;
            for (field, kinds) in fields {
                for kind in kinds
                    .as_str()
                    .ok_or("Invalid Noli required type")?
                    .split('|')
                {
                    let property = &object["properties"][field];
                    if (kind == "true" && resolve(root, property)?["const"] != true)
                        || (kind != "true" && !has_type(root, property, kind))
                    {
                        return Err(format!("Invalid bridge protocol type: {name}.{field}"));
                    }
                }
            }
        }
        for (name, values) in requirements["enums"]
            .as_object()
            .ok_or("Invalid Noli required enums")?
        {
            let enumeration = resolve(root, &root["$defs"][name])?;
            for value in values
                .as_array()
                .ok_or("Invalid Noli required enum values")?
            {
                if !enumeration["enum"]
                    .as_array()
                    .is_some_and(|values| values.contains(value))
                {
                    return Err(format!(
                        "Missing bridge protocol enum value: {name}.{value}"
                    ));
                }
            }
        }
        for (object, field, target, array) in [
            ("CapabilitiesResult", "capabilities", "Capabilities", false),
            ("ListResult", "discovery", "DiscoveryReport", false),
            ("DefinitionsResult", "definitions", "DefinitionView", true),
            ("WorkResult", "jobs", "JobView", true),
        ] {
            let property = resolve(root, &root["$defs"][object]["properties"][field])?;
            let nested = if array {
                resolve(root, &property["items"])?
            } else {
                property
            };
            if nested != resolve(root, &root["$defs"][target])? {
                return Err(format!("Invalid nested bridge contract: {object}.{field}"));
            }
        }
        // Optional additive fact `prevToolDurations`: a bridge that does not
        // declare it validates; a declared one must be an optional, non-null
        // array of `{toolName: string, durationMs: integer}`.
        let facts = resolve(root, &root["$defs"]["GatewayRequestParams"]["properties"]["facts"])?;
        if let Some(durations) = facts["properties"].get("prevToolDurations") {
            let invalid = || "Invalid bridge protocol type: RequestFacts.prevToolDurations".to_owned();
            let required = facts["required"].as_array()
                .is_some_and(|required| required.iter().any(|name| name == "prevToolDurations"));
            if required || !has_type(root, durations, "array") || has_type(root, durations, "null") { return Err(invalid()); }
            let item = object_fields(root, &resolve(root, durations)?["items"], &["toolName", "durationMs"])
                .map_err(|_| invalid())?;
            if !has_type(root, &item["properties"]["toolName"], "string")
                || !has_type(root, &item["properties"]["durationMs"], "number")
            { return Err(invalid()); }
        }
        let compaction = resolve(root, &root["$defs"]["ProducerCompactionParams"])?;
        let dispatch = &compaction["properties"]["dispatchSessionId"];
        if !has_type(root, dispatch, "string") || has_type(root, dispatch, "null") {
            return Err("Missing exact compaction dispatch binding: ProducerCompactionParams.dispatchSessionId".into());
        }
        let hello = object_fields(
            root,
            &root["$defs"]["HelloResult"],
            &["protocol", "capabilities"],
        )?;
        if resolve(root, &hello["properties"]["protocol"])?["const"] != 1 {
            return Err("Bridge protocol must be 1".into());
        }
        let capabilities = object_fields(root, &hello["properties"]["capabilities"], CAPABILITIES)?;
        for name in CAPABILITIES.iter().chain(HOST_CAPABILITIES) {
            let Some(declared) = capabilities["properties"].get(*name) else {
                return Err(format!("Missing bridge protocol field: {name}"));
            };
            let declared = resolve(root, declared)?;
            let native_provenance = *name == "gateway.native.provenance";
            // The api Noli requires a capability to negotiate, if any.
            let policy = if native_provenance {
                Some("native-provenance-v1")
            } else if *name == "host.forge_watch" {
                Some("main-only-v1")
            } else if HOST_CAPABILITIES.contains(name) {
                Some("session-v1")
            } else {
                None
            };
            // A bridge may pin any capability's api with `allOf`: the shared
            // state plus an `api` constant. Only a required policy must match.
            let capability = if let Some(parts) = declared["allOf"].as_array() {
                let mut state = None;
                let mut supported_policy = policy.is_none();
                for part in parts {
                    let part = resolve(root, part)?;
                    let api = part["properties"]["api"]["const"].as_str();
                    if api.is_some() && policy.is_none_or(|policy| api == Some(policy)) {
                        object_fields(root, part, &["api"])?;
                        supported_policy = true;
                    }
                    if part["oneOf"].is_array() || part["anyOf"].is_array()
                        || part["properties"].get("available").is_some() {
                        state = Some(part);
                    }
                }
                if !supported_policy {
                    return Err(format!("Invalid negotiated bridge policy: {name}"));
                }
                state.ok_or_else(|| format!("Missing negotiated bridge capability state: {name}"))?
            } else if policy.is_some() {
                return Err(format!("Missing negotiated bridge policy: {name}"));
            } else {
                declared
            };
            let branches = capability["oneOf"]
                .as_array()
                .or_else(|| capability["anyOf"].as_array());
            if let Some(branches) = branches {
                for branch in branches {
                    let branch = object_fields(root, branch, &["available", "api", "detail"])?;
                    if !has_type(root, &branch["properties"]["api"], "string")
                        || !has_type(root, &branch["properties"]["detail"], "string")
                    {
                        return Err("Invalid bridge capability metadata".into());
                    }
                    if !branch["properties"]["available"]["const"].is_boolean()
                        && !has_type(root, &branch["properties"]["available"], "boolean")
                    {
                        return Err("Invalid bridge capability state".into());
                    }
                }
                if branches.is_empty() {
                    return Err("Invalid bridge capability state".into());
                }
            } else {
                let capability = object_fields(root, capability, &["available", "api", "detail"])?;
                if !has_type(root, &capability["properties"]["api"], "string")
                    || !has_type(root, &capability["properties"]["detail"], "string")
                {
                    return Err("Invalid bridge capability metadata".into());
                }
                if !has_type(root, &capability["properties"]["available"], "boolean") {
                    return Err("Invalid bridge capability state".into());
                }
            }
        }
        let list = object_fields(root, &root["$defs"]["ListResult"], &["agents"])?;
        if !has_type(root, &list["properties"]["agents"], "array") {
            return Err("Invalid bridge agent list".into());
        }
        let agents = resolve(root, &list["properties"]["agents"])?;
        let agent = object_fields(
            root,
            &agents["items"],
            &[
                "id",
                "name",
                "kind",
                "parentId",
                "state",
                "live",
                "streaming",
                "activity",
                "definition",
                "createdAt",
                "lastActivity",
            ],
        )?;
        for (name, kind) in TELEMETRY {
            if !has_type(root, &agent["properties"][*name], kind)
                || !has_type(root, &agent["properties"][*name], "null")
            {
                return Err(format!("Missing nullable child telemetry: {name}"));
            }
        }
        let result = resolve(root, &root["$defs"]["Result"])?;
        let variants = result["anyOf"]
            .as_array()
            .or_else(|| result["oneOf"].as_array())
            .ok_or("Missing bridge result variants")?;
        // Definition names are not wire protocol. Locate the advertised output
        // result by its fields, regardless of the generator's chosen $defs name.
        let output = variants
            .iter()
            .filter_map(|variant| resolve(root, variant).ok())
            .find(|variant| {
                object_fields(root, variant, &["agentId", "text", "spans", "nextOffset"]).is_ok()
            })
            .ok_or("Missing child output result")?;
        let output = object_fields(root, output, &["agentId", "text", "spans", "nextOffset"])?;
        for (name, kind) in [
            ("agentId", "string"),
            ("text", "string"),
            ("spans", "array"),
            ("nextOffset", "integer"),
        ] {
            if !has_type(root, &output["properties"][name], kind) {
                return Err(format!("Invalid child output field: {name}"));
            }
        }
        if !has_type(root, &output["properties"]["nextOffset"], "null") {
            return Err("Child output nextOffset must be nullable".into());
        }
        let spans = resolve(root, &output["properties"]["spans"])?;
        let span = object_fields(
            root,
            &spans["items"],
            &["id", "role", "tool", "created_ms", "start", "end"],
        )?;
        for (name, kind) in [
            ("id", "string"),
            ("role", "string"),
            ("tool", "string"),
            ("created_ms", "number"),
            ("start", "integer"),
            ("end", "integer"),
        ] {
            if !has_type(root, &span["properties"][name], kind) {
                return Err(format!("Invalid child output span: {name}"));
            }
        }
        if !has_type(root, &span["properties"]["tool"], "null") {
            return Err("Child output tool must be nullable".into());
        }
        for name in requirements["results"]
            .as_array()
            .ok_or("Invalid Noli required results")?
        {
            let expected = resolve(
                root,
                &root["$defs"][name.as_str().ok_or("Invalid Noli result name")?],
            )?;
            if !variants
                .iter()
                .any(|variant| resolve(root, variant).is_ok_and(|variant| variant == expected))
            {
                return Err(format!("Missing bridge result: {name}"));
            }
        }
        Ok::<_, String>(())
    })();
    check.map_err(|error| format!("Update omp-noli explicitly: this Noli build requires protocol 1 with gateway.native.provenance (native-provenance-v1: private authenticated Messages dispatch, non-OAuth helper serialization, both Responses APIs and exact dispatch-bound OMP-owned compaction), gateway.bind, out-of-band gateway.request.register and producer.session/branch/compaction facts, agents.output, nullable child telemetry and authenticated Tasks read/write capabilities. {error}"))
}
fn client() -> UpdateResult<reqwest::Client> {
    reqwest::Client::builder()
        .https_only(true)
        .connect_timeout(Duration::from_secs(15))
        .timeout(Duration::from_secs(60))
        .user_agent("Noli-bridge-updater")
        .redirect(reqwest::redirect::Policy::custom(|attempt| {
            if attempt.previous().len() >= 3 {
                return attempt.error("too many redirects");
            }
            match attempt.previous().first() {
                Some(original) if archive_redirect(original, attempt.url()) => attempt.follow(),
                _ => attempt.error("unsafe redirect"),
            }
        }))
        .build()
        .map_err(|_| "Could not initialize GitHub bridge update checks".into())
}
/// A redirect may only lead to codeload's archive of the same commit as the
/// original archive request; release metadata requests never redirect.
fn archive_redirect(original: &reqwest::Url, target: &reqwest::Url) -> bool {
    let commit = |url: &reqwest::Url| url.path_segments().and_then(|mut segments| segments.next_back().map(str::to_owned))
        .filter(|commit| commit.len() == 40 && commit.bytes().all(|byte| byte.is_ascii_hexdigit()));
    let Some(expected) = commit(original).filter(|_| original.as_str().starts_with(ARCHIVES)) else { return false; };
    target.scheme() == "https" && target.host_str() == Some("codeload.github.com") && target.port().is_none()
        && target.username().is_empty() && target.password().is_none() && target.query().is_none()
        && target.path().starts_with("/MelonSmasher/omp-noli/") && commit(target).as_deref() == Some(expected.as_str())
}
async fn fetch(releases: &Releases, client: &reqwest::Client, url: &str, limit: usize) -> std::result::Result<Vec<u8>, ReleaseError> {
    let response = releases.get(client, url).await?;
    crate::release_http::body(url, crate::release_http::check_status(url, response)?, limit).await
}
async fn latest_release(releases: &Releases, client: &reqwest::Client) -> std::result::Result<(String, Active), ReleaseError> {
    let tag = releases.latest_stable_tag(REPOSITORY).await?;
    let version = tag_version(&tag)?.to_string();
    let refs = fetch(releases, client, &format!("{REPOSITORY}.git/info/refs?service=git-upload-pack"), 1024 * 1024).await?;
    let commit = advertised_commit(&refs, &tag)?;
    Ok((tag, Active { version, commit }))
}
/// The commit a release tag names, from git's smart-HTTP ref advertisement,
/// which uses no REST API quota. An annotated tag's commit is its peeled
/// `^{}` entry.
fn advertised_commit(advertisement: &[u8], tag: &str) -> UpdateResult<String> {
    let (direct, peeled) = (format!("refs/tags/{tag}"), format!("refs/tags/{tag}^{{}}"));
    let (mut tagged, mut target) = (None, None);
    let mut rest = advertisement;
    while !rest.is_empty() {
        let length = rest.get(..4).and_then(|prefix| std::str::from_utf8(prefix).ok())
            .filter(|prefix| prefix.bytes().all(|byte| byte.is_ascii_hexdigit()))
            .and_then(|prefix| usize::from_str_radix(prefix, 16).ok())
            .ok_or("Invalid git ref advertisement")?;
        // 0000 is a flush packet; a data packet includes its 4-byte length.
        if length == 0 { rest = &rest[4..]; continue; }
        let line = rest.get(4..length).ok_or("Invalid git ref advertisement")?;
        rest = &rest[length..];
        // Capabilities follow a NUL on the first ref.
        let line = line.split(|byte| *byte == 0 || *byte == b'\n').next().unwrap_or_default();
        let Some((id, name)) = std::str::from_utf8(line).ok().and_then(|line| line.split_once(' ')) else { continue; };
        if name == direct { tagged = Some(id); } else if name == peeled { target = Some(id); }
    }
    target.or(tagged).filter(|id| id.len() == 40 && id.bytes().all(|byte| byte.is_ascii_hexdigit()))
        .map(str::to_ascii_lowercase)
        .ok_or_else(|| "GitHub did not resolve the bridge release commit".into())
}
/// Reject a tag moved since this explicit installation resolved its identity.
async fn verify_tag_commit(releases: &Releases, client: &reqwest::Client, tag: &str, commit: &str) -> std::result::Result<(), ReleaseError> {
    let refs = fetch(releases, client, &format!("{REPOSITORY}.git/info/refs?service=git-upload-pack"), 1024 * 1024).await?;
    let advertised = advertised_commit(&refs, tag)?;
    if advertised != commit {
        return Err(format!("GitHub's omp-noli {tag} moved from {commit} to {advertised}; the selected bridge is kept").into());
    }
    Ok(())
}
/// The archive's single root directory and the commit named by its global
/// PAX `comment` record, which `git archive` (and so codeload) writes.
#[derive(Debug, PartialEq, Eq)]
struct ArchiveIdentity {
    root: std::ffi::OsString,
    commit: Option<String>,
}
/// The `comment` value of a PAX extended header (`<length> key=value\n` records).
fn pax_comment(mut body: &[u8]) -> UpdateResult<Option<String>> {
    let mut comment = None;
    while !body.is_empty() {
        let space = body.iter().position(|byte| *byte == b' ').ok_or("Invalid bridge archive PAX header")?;
        let length: usize = std::str::from_utf8(&body[..space]).ok().and_then(|text| text.parse().ok()).ok_or("Invalid bridge archive PAX header")?;
        let record = body.get(space + 1..length).filter(|_| length > space + 1).ok_or("Invalid bridge archive PAX header")?;
        let record = record.strip_suffix(b"\n").ok_or("Invalid bridge archive PAX header")?;
        if let Some(value) = record.strip_prefix(b"comment=") {
            comment = Some(String::from_utf8(value.to_vec()).map_err(|_| "Invalid bridge archive PAX header")?);
        }
        body = &body[length..];
    }
    Ok(comment)
}
fn extract(bytes: &[u8], directory: &Path) -> UpdateResult<ArchiveIdentity> {
    std::fs::create_dir_all(directory).map_err(|_| "Could not prepare bridge release directory")?;
    let decoder = flate2::read::GzDecoder::new(bytes);
    let mut archive = tar::Archive::new(decoder.take((LIMIT + 1) as u64));
    let mut total = 0_u64;
    let (mut root, mut commit) = (None, None);
    let mut count = 0;
    for entry in archive.entries().map_err(|_| "Invalid bridge archive")? {
        let mut entry = entry.map_err(|_| "Invalid bridge archive entry")?;
        count += 1;
        if count > 8192 {
            return Err("Bridge archive has too many entries".into());
        }
        if entry.header().entry_type().is_pax_global_extensions() {
            if entry.size() > 64 * 1024 {
                return Err("Bridge archive PAX header is too large".into());
            }
            let mut body = Vec::new();
            entry.read_to_end(&mut body).map_err(|_| "Invalid bridge archive PAX header")?;
            if let Some(comment) = pax_comment(&body)? {
                if commit.as_ref().is_some_and(|previous| previous != &comment) {
                    return Err("Bridge archive names conflicting commits".into());
                }
                commit = Some(comment);
            }
            continue;
        }
        let path = entry
            .path()
            .map_err(|_| "Invalid bridge archive path")?
            .into_owned();
        let path = safe_relative(path.to_str().ok_or("Invalid bridge archive path")?)?;
        let components: Vec<_> = path.components().collect();
        let first = components
            .first()
            .ok_or("Invalid bridge archive path")?
            .as_os_str()
            .to_owned();
        if root.as_ref().is_some_and(|previous| previous != &first) {
            return Err("Bridge archive has multiple roots".into());
        }
        root = Some(first);
        let kind = entry.header().entry_type();
        if !kind.is_file() && !kind.is_dir() {
            return Err("Bridge archive contains links or special files".into());
        }
        total = total
            .checked_add(entry.size())
            .ok_or("Bridge archive is too large")?;
        if total > LIMIT as u64 {
            return Err("Bridge archive is too large".into());
        }
        let relative: PathBuf = components
            .iter()
            .skip(1)
            .map(|part| part.as_os_str())
            .collect();
        if relative.as_os_str().is_empty() {
            if !kind.is_dir() {
                return Err("Invalid bridge archive root".into());
            }
            continue;
        }
        let destination = directory.join(relative);
        if kind.is_dir() {
            std::fs::create_dir_all(&destination)
                .map_err(|_| "Could not prepare bridge directory")?;
        } else {
            std::fs::create_dir_all(destination.parent().ok_or("Invalid bridge path")?)
                .map_err(|_| "Could not prepare bridge files")?;
            let mut output = noli_platform::fs::open_options()
                .write(true)
                .create_new(true)
                .open(destination)
                .map_err(|_| "Could not write bridge file (duplicate or unsafe path)")?;
            let expected = entry.size();
            let copied = std::io::copy(&mut entry, &mut output)
                .map_err(|_| "Could not extract bridge file")?;
            if copied != expected {
                return Err(
                    "Bridge archive is truncated or exceeds the decompressed size limit".into(),
                );
            }
            output
                .sync_all()
                .map_err(|_| "Could not persist bridge file")?;
        }
    }
    let mut decoder = archive.into_inner();
    std::io::copy(&mut decoder, &mut std::io::sink())
        .map_err(|_| "Invalid bridge archive checksum")?;
    if decoder.limit() == 0 {
        return Err("Bridge archive exceeds the decompressed size limit".into());
    }
    let root = root.ok_or("Empty bridge archive")?;
    Ok(ArchiveIdentity { root, commit })
}
#[cfg(test)]
fn select(data: &Path, selected: &Active) -> UpdateResult<()> {
    let temporary = data.join(format!("bridge-active-{}.json", uuid::Uuid::now_v7()));
    let bytes = serde_json::to_vec(selected).map_err(|_| "Could not encode active bridge")?;
    let result = (|| {
        std::fs::write(&temporary, bytes).map_err(|_| "Could not save active bridge")?;
        // Windows flushes only through a handle with write access.
        noli_platform::fs::open_options().write(true).open(&temporary)
            .and_then(|file| file.sync_all())
            .map_err(|_| "Could not persist active bridge")?;
        std::fs::rename(&temporary, data.join("bridge-active.json"))
            .map_err(|_| "Could not activate bridge release")?;
        Ok(())
    })();
    if result.is_err() {
        let _ = std::fs::remove_file(temporary);
    }
    result
}
fn persist_archive(data: &Path, selected: &Active, archive: &[u8]) -> UpdateResult<PathBuf> {
    let destination = selected.directory(data)?;
    if destination.exists() && validate_directory(&destination, &selected.version).is_ok() {
        return Ok(destination);
    }
    let staging = data
        .join("bridge-releases")
        .join(format!(".staging-{}", uuid::Uuid::now_v7()));
    let prepared = (|| {
        // Only the release commit's own source is accepted, not another
        // commit's archive that happens to carry the same version.
        let identity = extract(archive, &staging)?;
        if identity.root != *format!("omp-noli-{}", selected.commit) || identity.commit.as_deref() != Some(selected.commit.as_str()) {
            return Err("Bridge archive is not the source of the release commit".into());
        }
        validate_directory(&staging, &selected.version)?;
        if destination.exists() {
            // Quarantine only this manager's corrupted cache; never delete user files.
            let corrupt = data
                .join("bridge-releases")
                .join(format!(".corrupt-{}", uuid::Uuid::now_v7()));
            std::fs::rename(&destination, &corrupt)
                .map_err(|_| "Could not quarantine corrupt bridge cache")?;
            if std::fs::rename(&staging, &destination).is_err() {
                let _ = std::fs::rename(&corrupt, &destination);
                return Err("Could not repair bridge release cache".into());
            }
        } else {
            std::fs::rename(&staging, &destination)
                .map_err(|_| "Could not persist bridge release")?;
        }
        Ok(destination)
    })();
    if staging.exists() {
        let _ = std::fs::remove_dir_all(&staging);
    }
    prepared
}

impl Runtime {
    /// Read-only upstream discovery: never download, register or activate code.
    pub(crate) async fn check_bridge_update(self: &Arc<Self>) -> Result<()> {
        let Ok(guard) = self.omp_setup.bridge_check_gate.clone().try_lock_owned() else { return Ok(()); };
        self.update_setup(|state| {
            state.bridge_update.checking = true;
            if state.bridge_update.error_kind != Some(ui::OmpUpdateErrorKind::Update) { state.bridge_update.error = None; state.bridge_update.error_kind = None; }
        });
        let runtime = self.clone();
        tokio::spawn(async move {
            // Admission token: checks never wait; installation waits only after
            // its command has acknowledged acceptance.
            let _guard = guard;
            let managed = &runtime.omp_setup.managed;
            let current = managed.selection_async().await.ok().map(|selected| selected.bridge_version);
            let checked = tokio::select! {
                () = runtime.omp_setup.shutdown.cancelled() => Err("Bridge update check cancelled".into()),
                tag = managed.releases.latest_stable_tag(REPOSITORY) => tag.map_err(|error| error.message)
                    .and_then(|tag| tag_version(&tag).map(|version| version.to_string()))
                    .and_then(|latest| crate::omp_setup::offered_version(current.as_deref(), latest)),
            };
            runtime.update_setup(|state| state.bridge_update.current_version = current);
            runtime.update_setup(|state| crate::omp_setup::record_update_check(&mut state.bridge_update, checked));
        });
        Ok(())
    }
    pub(crate) async fn update_bridge(self: &Arc<Self>) -> Result<()> {
        self.install_managed_components(false, true).await
    }
    /// An incompatible selection needs an explicit update before agents launch.
    pub(crate) async fn selected_bridge_unusable(&self) -> bool {
        let (managed, bridges, data) = (self.omp_setup.managed.clone(), self.omp_setup.bridges.clone(), self.data_dir.clone());
        blocking(move || Ok(selected_unusable(&managed, &bridges, &data))).await.unwrap_or(false)
    }
    /// Freeze the upstream stable tag's commit and verify its source archive.
    pub(crate) async fn prepare_bridge_release(&self) -> std::result::Result<(Active, PathBuf), ReleaseError> {
        let (client, releases) = (client()?, &self.omp_setup.managed.releases);
        let (tag, selected) = latest_release(releases, &client).await?;
        if let Ok(installed) = self.omp_setup.managed.selection_async().await {
            let current = tag_version(&installed.bridge_version)?;
            let latest = tag_version(&selected.version)?;
            if current > latest {
                let active = Active { version: installed.bridge_version, commit: installed.bridge_commit };
                let path = active.directory(&self.data_dir)?;
                return Ok((active, path));
            }
            if current == latest && installed.bridge_commit != selected.commit { return Err("Upstream changed the installed bridge release identity; previous selection retained".into()); }
        }
        self.update_setup(|state| {
            state.bridge_update.current_version = self
                .omp_setup
                .managed
                .selection()
                .ok()
                .map(|selected| selected.bridge_version);
            state.bridge_update.available_version = Some(selected.version.clone());
            state.bridge_update.checked_ms = Some(crate::reactor::now_ms());
            state.bridge_update.can_update = true;
        });
        verify_tag_commit(releases, &client, &tag, &selected.commit).await?;
        let path = selected.directory(&self.data_dir)?;
        let bridges = self.omp_setup.bridges.clone();
        let (existing, version) = (path.clone(), selected.version.clone());
        if blocking(move || bridges.validate(&existing, &version)).await.is_ok() { return Ok((selected, path)); }
        self.update_setup(|state| state.bridge_update.phase = Some(ui::OmpUpdatePhase::Downloading));
        let archive = fetch(releases, &client, &format!("{ARCHIVES}/{}", selected.commit), LIMIT).await?;
        let (data, target) = (self.data_dir.clone(), selected.clone());
        let path = blocking(move || persist_archive(&data, &target, &archive)).await?;
        Ok((selected, path))
    }
    /// Never activates a bridge separately or performs network work at launch.
    /// A launch reuses a confirmed registration only while the paired runtime
    /// selection, bridge tree, settings revision and native plugin registry
    /// are unchanged; otherwise OMP re-links and re-confirms the bridge.
    pub(crate) async fn release_for_profile(&self, profile: &str) -> UpdateResult<()> {
        // A confirmed registration whose inputs are unchanged needs no gate, so
        // launches never queue behind another profile's OMP plugin commands.
        match self.observe_registration(profile).await {
            Ok((_, observed)) if self.omp_setup.bridges.registered(profile, &observed) => return Ok(()),
            Ok(_) => {}
            Err(error) => { self.omp_setup.bridges.forget(profile); return Err(error); }
        }
        // Linking mutates only this profile's plugin registry; serialize per profile.
        let gate = self.omp_setup.bridge_gate(profile);
        let _bridge = gate.lock().await;
        let result = self.register_selected(profile).await;
        if result.is_err() { self.omp_setup.bridges.forget(profile); }
        result
    }
    async fn register_selected(&self, profile: &str) -> UpdateResult<()> {
        let (directory, observed) = self.observe_registration(profile).await?;
        if self.omp_setup.bridges.registered(profile, &observed) { return Ok(()); }
        self.omp_setup.bridges.forget(profile);
        let failed = |_| "Could not register the selected private bridge".to_owned();
        let launcher = self.profile_launcher(profile).map_err(failed)?;
        self.link_bridge_using(&launcher, &directory).await.map_err(failed)?;
        let (_, before) = self.observe_registration(profile).await?;
        self.confirm_bridge_using(&launcher, &directory).await.map_err(failed)?;
        let (_, after) = self.observe_registration(profile).await?;
        // Record only state that stayed identical across OMP's confirming read.
        if before == after { self.omp_setup.bridges.record(profile, after); }
        Ok(())
    }
    /// Off-executor selection, bridge validation and native registry identity.
    async fn observe_registration(&self, profile: &str) -> UpdateResult<(PathBuf, Registration)> {
        let (_, settings) = self.core().settings().map_err(|error| error.to_string())?;
        let (managed, bridges, data, profile) = (self.omp_setup.managed.clone(), self.omp_setup.bridges.clone(), self.data_dir.clone(), profile.to_owned());
        let admission = self.omp_setup.bridge_observation.clone();
        #[cfg(test)]
        let hook = self.omp_setup.bridge_observation_hook.lock().clone();
        // Bound both admission and the caller's wait. A detached blocking worker
        // retains its permit, so retries cannot fill the shared blocking pool.
        tokio::time::timeout(Duration::from_secs(10), async move {
            let permit = admission.acquire_owned().await
                .map_err(|_| "Native bridge registration observation admission closed".to_owned())?;
            blocking(move || {
                let _permit = permit;
                #[cfg(test)]
                if let Some(hook) = hook { hook(); }
                let pair = managed.selection()?;
                let selection = serde_json::to_string(&pair).map_err(|_| "Invalid private OMP selection")?;
                let plugins = crate::managed_omp::ManagedRuntime::paths_at(&managed.state_root(&pair), &profile).config_root.join("plugins");
                let selected = Active { version: pair.bridge_version, commit: pair.bridge_commit };
                let directory = selected.directory(&data)?;
                let bridge = bridges.validate(&directory, &selected.version)?;
                // Native plugin commands run with the server data directory as cwd.
                let plugins = registry_identity(&plugins, &data)?;
                Ok((directory.clone(), Registration { selection, directory, bridge, settings, plugins }))
            }).await
        }).await.map_err(|_| "Native bridge registration observation timed out".to_owned())?
    }
}
async fn blocking<T: Send + 'static>(work: impl FnOnce() -> UpdateResult<T> + Send + 'static) -> UpdateResult<T> {
    tokio::task::spawn_blocking(work).await.map_err(|_| "Bridge validation was interrupted".to_owned())?
}
/// Whether this build refuses the selected bridge's release tree. A tree
/// that is missing altogether is damage, not a mismatch: launches report it
/// and Settings offers the update. Blocking.
fn selected_unusable(managed: &crate::managed_omp::ManagedRuntime, bridges: &BridgeCache, data: &Path) -> bool {
    // No selection yet: first-install preparation owns that case.
    let Ok(pair) = managed.selection() else { return false };
    let selected = Active { version: pair.bridge_version, commit: pair.bridge_commit };
    let Ok(directory) = selected.directory(data) else { return false };
    directory.is_dir() && bridges.validate(&directory, &selected.version).is_err()
}

#[cfg(test)]
fn fixture_schema() -> Value {
    let requirements: Value =
        serde_json::from_str(include_str!("bridge-public.schema.json")).unwrap();
    let mut defs = serde_json::Map::new();
    for (name, fields) in requirements["objects"].as_object().unwrap() {
        let mut properties = serde_json::Map::new();
        let mut required = Vec::new();
        for (name, kind) in fields.as_object().unwrap() {
            required.push(name.clone());
            let types: Vec<_> = kind.as_str().unwrap().split('|').collect();
            let value = if types == ["true"] {
                serde_json::json!({"const":true})
            } else if types.len() == 1 {
                serde_json::json!({"type":types[0]})
            } else {
                serde_json::json!({"type":types})
            };
            properties.insert(name.clone(), value);
        }
        defs.insert(
            name.clone(),
            serde_json::json!({"type":"object","required":required,"properties":properties}),
        );
    }
    defs["ProducerCompactionParams"]["properties"]["dispatchSessionId"] = serde_json::json!({"type":"string"});
    for (name, values) in requirements["enums"].as_object().unwrap() {
        defs.insert(name.clone(), serde_json::json!({"enum":values}));
    }
    let mut capabilities = serde_json::Map::new();
    for name in CAPABILITIES {
        let state = serde_json::json!({"type":"object","required":["available","api","detail"],"properties":{"available":{"type":"boolean"},"api":{"type":"string"},"detail":{"type":"string"}}});
        let declaration = if *name == "gateway.native.provenance" {
            serde_json::json!({"allOf":[state,{"type":"object","required":["api"],"properties":{"api":{"const":"native-provenance-v1"}}}]})
        } else {
            state
        };
        capabilities.insert((*name).into(), declaration);
    }
    for name in HOST_CAPABILITIES {
        capabilities.insert((*name).into(), serde_json::json!({"allOf":[
            {"type":"object","required":["available","api","detail"],"properties":{"available":{"type":"boolean"},"api":{"type":"string"},"detail":{"type":"string"}}},
            {"type":"object","required":["api"],"properties":{"api":{"const":if *name == "host.forge_watch" { "main-only-v1" } else { "session-v1" }}}}
        ]}));
    }
    defs.insert(
        "Capabilities".into(),
        serde_json::json!({"type":"object","required":CAPABILITIES,"properties":capabilities}),
    );
    let mut root = serde_json::json!({"$defs":defs});
    root["$defs"]["HelloResult"]["properties"]["protocol"] = serde_json::json!({"const":1});
    root["$defs"]["HelloResult"]["properties"]["capabilities"] =
        serde_json::json!({"$ref":"#/$defs/Capabilities"});
    root["$defs"]["HelloResult"]["required"]
        .as_array_mut()
        .unwrap()
        .extend([
            serde_json::json!("protocol"),
            serde_json::json!("capabilities"),
        ]);
    root["$defs"]["CapabilitiesResult"]["properties"]["capabilities"] =
        serde_json::json!({"$ref":"#/$defs/Capabilities"});
    root["$defs"]["ListResult"]["properties"]["agents"]["items"] =
        serde_json::json!({"$ref":"#/$defs/AgentView"});
    root["$defs"]["ListResult"]["properties"]["discovery"] =
        serde_json::json!({"$ref":"#/$defs/DiscoveryReport"});
    root["$defs"]["WorkResult"]["properties"]["jobs"]["items"] =
        serde_json::json!({"$ref":"#/$defs/JobView"});
    root["$defs"]["DefinitionsResult"]["properties"]["definitions"]["items"] =
        serde_json::json!({"$ref":"#/$defs/DefinitionView"});
    for (name, kind) in TELEMETRY {
        root["$defs"]["AgentView"]["properties"][*name] = serde_json::json!({"type":[kind,"null"]});
    }
    root["$defs"]["OutputResult"] = serde_json::json!({"type":"object","required":["agentId","text","spans","nextOffset"],"properties":{"agentId":{"type":"string"},"text":{"type":"string"},"nextOffset":{"type":["integer","null"]},"spans":{"type":"array","items":{"type":"object","required":["id","role","tool","created_ms","start","end"],"properties":{"id":{"type":"string"},"role":{"type":"string"},"tool":{"type":["string","null"]},"created_ms":{"type":"integer"},"start":{"type":"integer"},"end":{"type":"integer"}}}}}});
    let results: Vec<_> = requirements["results"]
        .as_array()
        .unwrap()
        .iter()
        .map(|name| serde_json::json!({"$ref":format!("#/$defs/{}",name.as_str().unwrap())}))
        .collect();
    let mut results = results;
    results.push(serde_json::json!({"$ref":"#/$defs/OutputResult"}));
    root["$defs"]["Result"] = serde_json::json!({"anyOf":results});
    root
}
#[cfg(test)]
pub(crate) fn fixture_package(directory: &Path, version: &str) {
    std::fs::create_dir_all(directory.join("protocol")).unwrap();
    // Inert test data, not an OMP bridge implementation.
    std::fs::write(
        directory.join("entry.ts"),
        "export default function fixture() {}\n",
    )
    .unwrap();
    std::fs::write(directory.join("package.json"), serde_json::to_vec(&serde_json::json!({"name":"omp-noli","version":version,"omp":{"extensions":["./entry.ts"]}})).unwrap()).unwrap();
    std::fs::write(
        directory.join("protocol/noli-bridge.schema.json"),
        serde_json::to_vec(&fixture_schema()).unwrap(),
    )
    .unwrap();
}
#[cfg(test)]
pub(crate) fn seed_fixture(data: &Path) -> PathBuf {
    if let Some((_, directory)) = active(data) {
        return directory;
    }
    let selected = Active {
        version: FIXTURE_VERSION.into(),
        commit: "a".repeat(40),
    };
    let directory = selected.directory(data).unwrap();
    fixture_package(&directory, &selected.version);
    select(data, &selected).unwrap();
    directory
}
/// Pins omp-noli `v{version}` at `commit`, and has GitHub advertise that
/// annotated tag at the same commit.
#[cfg(test)]
pub(crate) fn pin_release(releases: &Releases, version: &str, commit: &str) {
    let tag = format!("v{version}");
    releases.pin(crate::release_http::Pins { bridge_tag: tag.clone().into(), bridge_commit: commit.to_owned().into(), ..releases.pins() });
    advertise_tag(releases, &tag, commit);
}
/// Has GitHub's ref advertisement name `commit` for the annotated `tag`.
#[cfg(test)]
pub(crate) fn advertise_tag(releases: &Releases, tag: &str, commit: &str) {
    use crate::release_http::Reply;
    let refs = advertisement(&[(&"f".repeat(40), "HEAD"), (&"e".repeat(40), &format!("refs/tags/{tag}")), (commit, &format!("refs/tags/{tag}^{{}}"))]);
    releases.script(&format!("{REPOSITORY}.git/info/refs?service=git-upload-pack"), Reply::ok(refs));
}
/// A git smart-HTTP v0 ref advertisement, as GitHub serves it.
#[cfg(test)]
fn advertisement(refs: &[(&str, &str)]) -> Vec<u8> {
    let packet = |line: &str| format!("{:04x}{line}", line.len() + 4);
    let mut text = packet("# service=git-upload-pack\n") + "0000";
    for (index, (id, name)) in refs.iter().enumerate() {
        text += &packet(&if index == 0 { format!("{id} {name}\0multi_ack side-band-64k\n") } else { format!("{id} {name}\n") });
    }
    (text + "0000").into_bytes()
}

// Unix only: FIFO and symbolic link fixtures.
#[cfg(all(test, unix))]
mod tests {
    use super::*;

    #[test]
    fn registry_fingerprint_rejects_fifo_without_waiting_for_a_writer() {
        let dir = tempfile::tempdir().unwrap();
        let fifo = dir.path().join("package.json");
        nix::unistd::mkfifo(&fifo, nix::sys::stat::Mode::S_IRUSR | nix::sys::stat::Mode::S_IWUSR).unwrap();
        let (send, receive) = std::sync::mpsc::channel();
        let plugins = dir.path().to_owned();
        std::thread::spawn(move || send.send(registry_identity(&plugins, &plugins)).unwrap());
        let error = receive.recv_timeout(Duration::from_secs(1)).expect("FIFO fingerprint must return promptly").unwrap_err();
        assert!(error.contains("not a regular file"), "{error}");
    }

    #[test]
    fn registry_fingerprint_rejects_oversize_and_symlink_files() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("package.json");
        std::fs::File::create(&file).unwrap().set_len(REGISTRY_LIMIT + 1).unwrap();
        assert!(registry_identity(dir.path(), dir.path()).unwrap_err().contains("1 MiB limit"));
        std::fs::remove_file(&file).unwrap();
        // Even a dangling symlink must be rejected rather than recorded as absent.
        std::os::unix::fs::symlink("absent.json", &file).unwrap();
        assert!(registry_identity(dir.path(), dir.path()).unwrap_err().contains("Could not open native registry"));
    }

    #[test]
    fn registry_fingerprint_records_not_found_but_propagates_other_errors() {
        let dir = tempfile::tempdir().unwrap();
        let absent = registry_identity(dir.path(), dir.path()).unwrap();
        assert_eq!(registry_identity(dir.path(), dir.path()).unwrap(), absent);
        std::fs::write(dir.path().join("package.json"), b"{}").unwrap();
        assert_ne!(registry_identity(dir.path(), dir.path()).unwrap(), absent);
        std::fs::create_dir(dir.path().join("installed_plugins.json")).unwrap();
        assert!(registry_identity(dir.path(), dir.path()).unwrap_err().contains("not a regular file"));
    }

    fn candidate(version: &str) -> Active {
        Active {
            version: version.into(),
            commit: "b".repeat(40),
        }
    }
    fn gzip(bytes: &[u8]) -> Vec<u8> {
        let mut encoder = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::fast());
        std::io::Write::write_all(&mut encoder, bytes).unwrap();
        encoder.finish().unwrap()
    }
    /// A codeload-shaped archive: a global PAX header naming `comment` and a
    /// single `root` directory holding a compatible package.
    fn archive(version: &str, root: &str, comment: Option<&str>) -> Vec<u8> {
        let package = tempfile::tempdir().unwrap();
        fixture_package(package.path(), version);
        let mut builder = tar::Builder::new(Vec::new());
        if let Some(comment) = comment {
            // A record's length counts its own decimal digits.
            let base = " comment=\n".len() + comment.len();
            let record = format!("{} comment={comment}\n", if base + 2 < 100 { base + 2 } else { base + 3 });
            let mut header = tar::Header::new_ustar();
            header.set_entry_type(tar::EntryType::XGlobalHeader);
            header.set_size(record.len() as u64);
            header.set_mode(0o644);
            header.set_cksum();
            builder.append_data(&mut header, "pax_global_header", record.as_bytes()).unwrap();
        }
        for name in [
            "package.json",
            "entry.ts",
            "protocol/noli-bridge.schema.json",
        ] {
            builder
                .append_path_with_name(package.path().join(name), format!("{root}/{name}"))
                .unwrap();
        }
        let mut header = tar::Header::new_gnu();
        header.set_size(12);
        header.set_mode(0o644);
        header.set_cksum();
        builder
            .append_data(
                &mut header,
                format!("{root}/src/new-module.ts"),
                b"new module\n\n".as_slice(),
            )
            .unwrap();
        gzip(&builder.into_inner().unwrap())
    }
    #[test]
    fn validation_cache_reparses_changed_trees_and_never_records_failures() {
        let dir = tempfile::tempdir().unwrap();
        let version = FIXTURE_VERSION.to_owned();
        fixture_package(dir.path(), &version);
        let cache = BridgeCache::default();
        let recorded = |cache: &BridgeCache| cache.releases.lock().get(dir.path()).cloned();
        let first = cache.validate(dir.path(), &version).unwrap();
        assert_eq!(recorded(&cache), Some((version.clone(), first)));
        assert_eq!(cache.validate(dir.path(), &version).unwrap(), first);
        // Version mismatch is never satisfied by the cached entry; failure forgets it.
        assert!(cache.validate(dir.path(), "0.10.3").is_err());
        assert_eq!(recorded(&cache), None);
        cache.validate(dir.path(), &version).unwrap();
        // Same-size schema rewrite changes identity and fails, every time.
        let schema = dir.path().join("protocol/noli-bridge.schema.json");
        let original = std::fs::read(&schema).unwrap();
        let mut broken = vec![b' '; original.len()];
        broken[0] = b'{';
        broken[original.len() - 1] = b'}';
        std::fs::write(&schema, &broken).unwrap();
        for _ in 0..2 {
            assert!(cache.validate(dir.path(), &version).is_err());
            assert_eq!(recorded(&cache), None, "failures are never recorded");
        }
        // Restoring the bytes revalidates under a new tree identity.
        std::fs::write(&schema, &original).unwrap();
        let restored = cache.validate(dir.path(), &version).unwrap();
        assert_ne!(restored, first);
        // New files alter the walked identity; unsafe links fail limits.
        std::fs::write(dir.path().join("added.ts"), "x").unwrap();
        assert_ne!(cache.validate(dir.path(), &version).unwrap(), restored);
        std::os::unix::fs::symlink("entry.ts", dir.path().join("unsafe.ts")).unwrap();
        assert!(cache.validate(dir.path(), &version).is_err());
        assert_eq!(recorded(&cache), None);
    }
    #[test]
    fn corrupt_cache_is_repaired_and_invalid_pointer_recovers_cached_release() {
        let dir = tempfile::tempdir().unwrap();
        let selected = candidate(FIXTURE_VERSION);
        let path = selected.directory(dir.path()).unwrap();
        fixture_package(&path, &selected.version);
        std::fs::write(path.join("protocol/noli-bridge.schema.json"), "{}").unwrap();
        let release = archive(&selected.version, &format!("omp-noli-{}", selected.commit), Some(&selected.commit));
        persist_archive(dir.path(), &selected, &release).unwrap();
        validate_directory(&path, &selected.version).unwrap();
        std::fs::write(dir.path().join("bridge-active.json"), "corrupt").unwrap();
        assert!(selected_directory(dir.path()).is_err());
        assert_eq!(cached(dir.path()).unwrap().1, path);
    }
    /// A refused protocol is reported as unusable; detection never authorizes
    /// an installation, even when the selected bridge can no longer launch.
    #[test]
    fn only_an_unusable_selected_bridge_requires_preparation() {
        let dir = tempfile::tempdir().unwrap();
        let managed = crate::managed_omp::ManagedRuntime::new(dir.path());
        let bridges = BridgeCache::default();
        assert!(!selected_unusable(&managed, &bridges, dir.path()), "nothing selected");
        crate::managed_omp::seed_fixture(dir.path());
        let directory = seed_fixture(dir.path());
        assert!(!selected_unusable(&managed, &bridges, dir.path()), "usable selection");
        // A bridge without this build's required protocol, as after an upgrade.
        std::fs::write(directory.join("protocol/noli-bridge.schema.json"), "{}").unwrap();
        assert!(selected_unusable(&managed, &bridges, dir.path()), "refused protocol");
        std::fs::remove_dir_all(&directory).unwrap();
        assert!(!selected_unusable(&managed, &bridges, dir.path()), "missing release");
    }
    /// A compatible archive of the same version from another commit, or one
    /// whose root or PAX commit disagrees, is never installed as the release.
    #[test]
    fn archives_of_other_commits_are_rejected() {
        let dir = tempfile::tempdir().unwrap();
        let selected = candidate(FIXTURE_VERSION);
        let other = "c".repeat(40);
        let root = format!("omp-noli-{}", selected.commit);
        for (label, bytes) in [
            ("other commit", archive(&selected.version, &format!("omp-noli-{other}"), Some(&other))),
            ("other root", archive(&selected.version, &format!("omp-noli-{other}"), Some(&selected.commit))),
            ("other PAX commit", archive(&selected.version, &root, Some(&other))),
            ("no PAX commit", archive(&selected.version, &root, None)),
            ("short root", archive(&selected.version, &format!("omp-noli-{}", &selected.commit[..7]), Some(&selected.commit))),
        ] {
            let error = persist_archive(dir.path(), &selected, &bytes).unwrap_err();
            assert!(error.contains("not the source of the release commit"), "{label}: {error}");
            assert!(!selected.directory(dir.path()).unwrap().exists(), "{label}");
        }
        assert_eq!(std::fs::read_dir(dir.path().join("bridge-releases")).unwrap().count(), 0, "staging is removed");
    }
    #[test]
    fn archive_redirects_stay_on_the_same_commits_codeload_archive() {
        let commit = "c".repeat(40);
        let url = |text: &str| reqwest::Url::parse(text).unwrap();
        let original = url(&format!("{ARCHIVES}/{commit}"));
        assert!(archive_redirect(&original, &url(&format!("https://codeload.github.com/MelonSmasher/omp-noli/legacy.tar.gz/refs/x/{commit}"))));
        for target in [
            format!("https://codeload.github.com/MelonSmasher/omp-noli/tar.gz/{}", "d".repeat(40)),
            format!("https://codeload.github.com/Other/omp-noli/tar.gz/{commit}"),
            format!("https://codeload.github.com.attacker.example/MelonSmasher/omp-noli/tar.gz/{commit}"),
            format!("https://example.com/MelonSmasher/omp-noli/tar.gz/{commit}"),
            format!("http://codeload.github.com/MelonSmasher/omp-noli/tar.gz/{commit}"),
            format!("https://codeload.github.com:444/MelonSmasher/omp-noli/tar.gz/{commit}"),
            format!("https://codeload.github.com/MelonSmasher/omp-noli/tar.gz/{commit}?x=y"),
        ] {
            assert!(!archive_redirect(&original, &url(&target)), "{target}");
        }
        // Release metadata requests (redirect, ref advertisement) never redirect.
        let target = url(&format!("{ARCHIVES}/{commit}"));
        assert!(!archive_redirect(&url("https://github.com/MelonSmasher/omp-noli.git/info/refs?service=git-upload-pack"), &target));
        assert!(!archive_redirect(&url(&format!("https://github.com/MelonSmasher/omp-noli/releases/{commit}")), &target));
    }
    #[test]
    fn adversarial_bridge_without_native_provenance_requires_explicit_update() {
        let directory = tempfile::tempdir().unwrap();
        fixture_package(directory.path(), FIXTURE_VERSION);
        let schema_path = directory.path().join("protocol/noli-bridge.schema.json");
        let mut schema: Value = serde_json::from_slice(&std::fs::read(&schema_path).unwrap()).unwrap();
        schema["$defs"]["Capabilities"]["properties"].as_object_mut().unwrap().remove("gateway.native.provenance");
        schema["$defs"]["Capabilities"]["required"].as_array_mut().unwrap()
            .retain(|name| name != "gateway.native.provenance");
        std::fs::write(&schema_path, serde_json::to_vec(&schema).unwrap()).unwrap();
        let error = validate_directory(directory.path(), FIXTURE_VERSION)
            .expect_err("a bridge lacking Responses producer/session and OMP compaction support cannot be selected");
        assert!(error.contains("gateway.native.provenance"), "{error}");
        assert!(error.to_ascii_lowercase().contains("update"), "the rejection must identify the explicit recovery action: {error}");
    }

    #[test]
    fn adversarial_native_provenance_requires_its_exact_semantic_policy() {
        let schema = fixture_schema();
        validate_contract(&schema).unwrap();
        for api in ["public", "internal", "main-only-v1", "native-provenance-v0"] {
            let mut incompatible = schema.clone();
            incompatible["$defs"]["Capabilities"]["properties"]["gateway.native.provenance"]["allOf"][1]["properties"]["api"]["const"] = serde_json::json!(api);
            let error = validate_contract(&incompatible).unwrap_err();
            assert!(error.contains("gateway.native.provenance"), "{error}");
        }
    }

    // omp-noli 0.1.0 pins `gateway.request.register` to `api: "public"` with
    // `allOf`; a pinned capability is still the same state Noli consumes.
    #[test]
    fn capability_pinned_with_all_of_validates_only_with_its_state() {
        let mut schema = fixture_schema();
        let state = schema["$defs"]["Capabilities"]["properties"]["gateway.request.register"].clone();
        let pin = serde_json::json!({"type":"object","required":["api"],"properties":{"api":{"const":"public"}}});
        schema["$defs"]["CapabilityState"] = state;
        schema["$defs"]["Capabilities"]["properties"]["gateway.request.register"] =
            serde_json::json!({"allOf":[{"$ref":"#/$defs/CapabilityState"}, pin]});
        validate_contract(&schema).unwrap();
        let mut stateless = schema.clone();
        stateless["$defs"]["Capabilities"]["properties"]["gateway.request.register"]["allOf"]
            .as_array_mut().unwrap().remove(0);
        let error = validate_contract(&stateless).unwrap_err();
        assert!(error.contains("gateway.request.register"), "{error}");
    }

    #[test]
    fn structural_contract_accepts_additions_but_rejects_missing_or_wrong_fields() {
        let mut schema = fixture_schema();
        validate_contract(&schema).unwrap();
        schema["$defs"]["future"] = serde_json::json!({"type":"string"});
        schema["$defs"]["AgentView"]["properties"]["future"] =
            serde_json::json!({"type":"boolean"});
        validate_contract(&schema).unwrap();
        for (name, _) in TELEMETRY {
            let mut broken = schema.clone();
            broken["$defs"]["AgentView"]["properties"][*name] =
                serde_json::json!({"type":"string"});
            assert!(validate_contract(&broken).is_err());
        }
        for (object, field) in [
            ("OutputResult", "spans"),
            ("WorkResult", "hiddenQueued"),
            ("HelloResult", "protocol"),
        ] {
            let mut broken = schema.clone();
            broken["$defs"][object]["properties"]
                .as_object_mut()
                .unwrap()
                .remove(field);
            assert!(validate_contract(&broken).is_err());
        }
    }
    #[test]
    fn generated_child_contract_accepts_numeric_telemetry_and_renamed_result() {
        let mut schema = fixture_schema();
        for (name, kind) in TELEMETRY {
            schema["$defs"]["AgentView"]["properties"][*name] =
                serde_json::json!({"anyOf":[{"type":"null"},{"type":kind}]});
        }
        let mut output = schema["$defs"]
            .as_object_mut()
            .unwrap()
            .remove("OutputResult")
            .unwrap();
        output["properties"]["spans"]["items"]["properties"]["created_ms"] =
            serde_json::json!({"type":"number"});
        schema["$defs"]["AgentOutputResult"] = output.clone();
        *schema["$defs"]["Result"]["anyOf"]
            .as_array_mut()
            .unwrap()
            .last_mut()
            .unwrap() = serde_json::json!({"$ref":"#/$defs/AgentOutputResult"});
        validate_contract(&schema).unwrap();
        // Integer schemas also represent valid numeric counts.
        schema["$defs"]["AgentView"]["properties"]["requests"] =
            serde_json::json!({"type":["integer","null"]});
        validate_contract(&schema).unwrap();
        // Inline results work too; only an advertised result is installable.
        *schema["$defs"]["Result"]["anyOf"]
            .as_array_mut()
            .unwrap()
            .last_mut()
            .unwrap() = output;
        validate_contract(&schema).unwrap();
        schema["$defs"]["Result"]["anyOf"]
            .as_array_mut()
            .unwrap()
            .pop();
        assert!(
            validate_contract(&schema)
                .unwrap_err()
                .contains("Missing child output result")
        );
    }
    #[test]
    fn generated_gateway_contract_accepts_numeric_expiry_and_boolean_readiness() {
        let mut schema = fixture_schema();
        schema["$defs"]["GatewayBindResult"]["properties"]["expires_ms"] =
            serde_json::json!({"type":"number"});
        schema["$defs"]["GatewayReadyResult"]["properties"]["bound"] =
            serde_json::json!({"type":"boolean"});
        validate_contract(&schema).unwrap();
        schema["$defs"]["GatewayBindResult"]["properties"]["expires_ms"] =
            serde_json::json!({"type":"integer"});
        validate_contract(&schema).unwrap();
        for (object, field) in [
            ("GatewayBindResult", "expires_ms"),
            ("GatewayReadyResult", "bound"),
        ] {
            let mut broken = schema.clone();
            broken["$defs"][object]["properties"][field] = serde_json::json!({"type":"string"});
            assert!(validate_contract(&broken).is_err());
        }
    }
    #[test]
    fn non_current_compaction_provenance_is_rejected_before_bridge_binding() {
        let mut schema = fixture_schema();
        schema["$defs"]["Capabilities"]["properties"]["gateway.native.provenance"]["allOf"][1]["properties"]
            ["api"]["const"] = serde_json::json!("native-provenance-v2");
        assert!(
            validate_contract(&schema).is_err(),
            "a non-current policy cannot attest exact compaction dispatch ownership"
        );
    }
    #[test]
    fn compaction_dispatch_binding_must_be_declared_as_a_string() {
        for declaration in [serde_json::Value::Null, serde_json::json!({"type":"integer"}), serde_json::json!({"type":["string","null"]})] {
            let mut schema = fixture_schema();
            schema["$defs"]["ProducerCompactionParams"]["properties"]["dispatchSessionId"] = declaration;
            assert!(validate_contract(&schema).is_err());
        }
    }
    #[test]
    fn digest_bound_registration_and_missing_producer_facts_are_refused() {
        // The published 0.9.7 shape: register binds a body digest and no
        // producer facts exist. Each difference alone keeps a bridge out.
        let mut digest_bound = fixture_schema();
        digest_bound["$defs"]["GatewayRequestParams"] = serde_json::json!({"type":"object","required":["sessionId","facts","request"],
            "properties":{"sessionId":{"type":"string"},"facts":{"type":"object"},"request":{"type":"object"}}});
        assert!(validate_contract(&digest_bound).unwrap_err().contains("ompSessionId"));
        for name in ["ProducerSessionParams", "ProducerBranchParams", "ProducerCompactionParams"] {
            let mut missing = fixture_schema();
            missing["$defs"].as_object_mut().unwrap().remove(name);
            assert!(validate_contract(&missing).is_err(), "{name}");
        }
        let mut untyped = fixture_schema();
        untyped["$defs"]["ProducerSessionParams"]["properties"]["parentOmpSessionId"] = serde_json::json!({"type":"string"});
        assert!(validate_contract(&untyped).unwrap_err().contains("parentOmpSessionId"));
    }
    #[test]
    fn optional_prev_tool_durations_fact_validates_absent_or_well_typed_only() {
        use serde_json::json;
        let with = |durations: serde_json::Value, required: bool| {
            let mut schema = fixture_schema();
            schema["$defs"]["ToolDuration"] = json!({"type":"object","required":["toolName","durationMs"],"additionalProperties":false,
                "properties":{"toolName":{"type":"string","minLength":1},"durationMs":{"type":"integer","minimum":0}}});
            schema["$defs"]["RequestFacts"] = json!({"type":"object","properties":{"prevToolDurations":durations},
                "required": if required { json!(["prevToolDurations"]) } else { json!([]) }});
            schema["$defs"]["GatewayRequestParams"]["properties"]["facts"] = json!({"$ref":"#/$defs/RequestFacts"});
            validate_contract(&schema)
        };
        // A bridge without the field (every published release) still validates.
        validate_contract(&fixture_schema()).unwrap();
        let good = json!({"type":"array","minItems":1,"maxItems":32,"items":{"$ref":"#/$defs/ToolDuration"}});
        with(good.clone(), false).unwrap();
        for (bad, required) in [
            (good.clone(), true),
            (json!({"type":["array","null"],"items":{"$ref":"#/$defs/ToolDuration"}}), false),
            (json!({"type":"object"}), false),
            (json!({"type":"array","items":{"type":"object","required":["toolName"],"properties":{"toolName":{"type":"string"}}}}), false),
            (json!({"type":"array","items":{"type":"object","required":["toolName","durationMs"],
                "properties":{"toolName":{"type":"string"},"durationMs":{"type":"string"}}}}), false),
        ] {
            assert!(with(bad.clone(), required).unwrap_err().contains("prevToolDurations"), "{bad} {required}");
        }
    }
    #[test]
    fn tasks_policies_allow_negotiation_but_reject_missing_or_unrestricted_declarations() {
        let schema = fixture_schema();
        validate_contract(&schema).unwrap();
        for name in HOST_CAPABILITIES {
            assert!(!schema["$defs"]["Capabilities"]["required"].as_array().unwrap().iter().any(|value| value.as_str() == Some(*name)));
            let mut missing = schema.clone();
            missing["$defs"]["Capabilities"]["properties"].as_object_mut().unwrap().remove(*name);
            assert!(validate_contract(&missing).unwrap_err().contains(name));
            let mut unrestricted = schema.clone();
            unrestricted["$defs"]["Capabilities"]["properties"][*name]["allOf"][1]["properties"]["api"] = serde_json::json!({"type":"string"});
            assert!(validate_contract(&unrestricted).unwrap_err().contains(name));
            let mut missing_state = schema.clone();
            missing_state["$defs"]["Capabilities"]["properties"][*name]["allOf"].as_array_mut().unwrap().remove(0);
            assert!(validate_contract(&missing_state).unwrap_err().contains(name));
        }
    }
    #[test]
    fn watch_policy_requires_its_exact_declaration() {
        let schema = fixture_schema();
        validate_contract(&schema).unwrap();
        let mut missing = schema.clone();
        missing["$defs"]["Capabilities"]["properties"]
            .as_object_mut()
            .unwrap()
            .remove("host.forge_watch");
        assert!(
            validate_contract(&missing)
                .unwrap_err()
                .contains("host.forge_watch")
        );
        for api in ["session-v1", "unrestricted"] {
            let mut invalid = schema.clone();
            invalid["$defs"]["Capabilities"]["properties"]["host.forge_watch"]["allOf"][1]["properties"]["api"]["const"] = serde_json::json!(api);
            assert!(validate_contract(&invalid).unwrap_err().contains("host.forge_watch"));
        }
        let mut missing_state = schema;
        missing_state["$defs"]["Capabilities"]["properties"]["host.forge_watch"]["allOf"].as_array_mut().unwrap().remove(0);
        assert!(validate_contract(&missing_state).unwrap_err().contains("host.forge_watch"));
    }

    #[test]
    fn manifest_rejects_hooks_dependencies_and_unsafe_files_without_execution() {
        let dir = tempfile::tempdir().unwrap();
        let version = FIXTURE_VERSION.to_owned();
        fixture_package(dir.path(), &version);
        validate_directory(dir.path(), &version).unwrap();
        // Only an exact stable version is accepted.
        assert!(validate_directory(dir.path(), "0.1.0-rc.1").is_err());
        for extra in [
            serde_json::json!({"scripts":{"postinstall":"touch marker"}}),
            serde_json::json!({"dependencies":{"bad":"1"}}),
        ] {
            let manifest_path = dir.path().join("package.json");
            let mut manifest: Value =
                serde_json::from_slice(&std::fs::read(&manifest_path).unwrap()).unwrap();
            manifest
                .as_object_mut()
                .unwrap()
                .extend(extra.as_object().unwrap().clone());
            std::fs::write(&manifest_path, serde_json::to_vec(&manifest).unwrap()).unwrap();
            assert!(validate_directory(dir.path(), &version).is_err());
            fixture_package(dir.path(), &version);
        }
        std::os::unix::fs::symlink("entry.ts", dir.path().join("unsafe.ts")).unwrap();
        assert!(validate_directory(dir.path(), &version).is_err());
        assert!(!dir.path().join("marker").exists());
    }
    #[test]
    fn archives_reject_links_duplicates_multiple_roots_and_overflow() {
        for case in ["link", "duplicate", "roots", "overflow"] {
            let dir = tempfile::tempdir().unwrap();
            let mut builder = tar::Builder::new(Vec::new());
            let mut header = tar::Header::new_gnu();
            header.set_mode(0o644);
            if case == "link" {
                header.set_entry_type(tar::EntryType::Symlink);
                header.set_size(0);
                header.set_link_name("../../escape").unwrap();
                header.set_cksum();
                builder
                    .append_data(&mut header, "root/file", std::io::empty())
                    .unwrap();
            } else if case == "overflow" {
                header.set_size(LIMIT as u64 + 1);
                header.set_cksum();
                builder
                    .append_data(
                        &mut header,
                        "root/file",
                        std::io::repeat(0).take(LIMIT as u64 + 1),
                    )
                    .unwrap();
            } else {
                header.set_size(1);
                header.set_cksum();
                builder
                    .append_data(&mut header, "root/file", b"x".as_slice())
                    .unwrap();
                builder
                    .append_data(
                        &mut header,
                        if case == "duplicate" {
                            "root/file"
                        } else {
                            "other/file"
                        },
                        b"x".as_slice(),
                    )
                    .unwrap();
            }
            assert!(
                extract(&gzip(&builder.into_inner().unwrap()), dir.path()).is_err(),
                "{case}"
            );
        }
        for path in [
            "../escape",
            "/absolute",
            "C:/escape",
            "root/../escape",
            "root\\escape",
        ] {
            assert!(safe_relative(path).is_err());
        }
    }
    #[test]
    fn non_current_hello_protocol_is_rejected() {
        let mut schema = fixture_schema();
        schema["$defs"]["HelloResult"]["properties"]["protocol"] = serde_json::json!({"const":2});
        assert!(validate_contract(&schema).is_err());
    }

    #[test]
    fn stable_versions_and_read_only_selection_reject_bad_metadata() {
        assert!(tag_version("v0.1.1").unwrap() > tag_version("v0.1.0").unwrap());
        for tag in ["v0.1.0-rc.1", "v0.1.0+build", "../escape"] {
            assert!(tag_version(tag).is_err());
        }
        let dir = tempfile::tempdir().unwrap();
        assert!(selected_directory(dir.path()).is_err());
        assert_eq!(std::fs::read_dir(dir.path()).unwrap().count(), 0);
    }
    #[test]
    fn advertised_tags_resolve_to_their_commit() {
        let (commit, object) = ("C".repeat(40), "e".repeat(40));
        let annotated = advertisement(&[(&"f".repeat(40), "HEAD"), (&object, "refs/tags/v1.2.3"), (&commit, "refs/tags/v1.2.3^{}"), (&"d".repeat(40), "refs/tags/v1.2.30")]);
        assert_eq!(advertised_commit(&annotated, "v1.2.3").unwrap(), "c".repeat(40));
        let lightweight = advertisement(&[(&"f".repeat(40), "HEAD"), (&object, "refs/tags/v1.2.3")]);
        assert_eq!(advertised_commit(&lightweight, "v1.2.3").unwrap(), object);
        assert!(advertised_commit(&lightweight, "v1.2.4").is_err(), "absent tag");
        assert!(advertised_commit(&advertisement(&[("short", "refs/tags/v1.2.3")]), "v1.2.3").is_err(), "invalid id");
        assert!(advertised_commit(&annotated[..annotated.len() - 10], "v1.2.3").is_err(), "truncated packet");
        assert!(advertised_commit(b"zzzz", "v1.2.3").is_err(), "invalid length");
    }
    /// Dynamic stable discovery freezes one commit; later tag movement is refused.
    #[tokio::test]
    async fn upstream_bridge_resolves_stable_tag_and_rejects_movement() {
        let releases = Releases::default();
        let client = client().unwrap();
        pin_release(&releases, "99.0.0", &"b".repeat(40));
        let (tag, selected) = latest_release(&releases, &client).await.unwrap();
        assert_eq!((tag.as_str(), selected.version.as_str(), selected.commit.as_str()), ("v99.0.0", "99.0.0", "b".repeat(40).as_str()));
        advertise_tag(&releases, &tag, &"c".repeat(40));
        assert!(verify_tag_commit(&releases, &client, &tag, &selected.commit).await.is_err());
        advertise_tag(&releases, "v99.0.1", &selected.commit);
        assert!(latest_release(&releases, &client).await.is_err(), "missing release tag");
        pin_release(&releases, "99.0.1", &"c".repeat(40));
        let (_, next) = latest_release(&releases, &client).await.unwrap();
        assert_eq!(next.version, "99.0.1");
        assert_ne!(next.commit, selected.commit);
    }
    #[tokio::test]
    #[ignore = "real GitHub release contract smoke; no registration or code execution"]
    async fn github_current_release_archive_read_only_smoke() {
        let (releases, client) = (Releases::network(), client().unwrap());
        let (tag, selected) = latest_release(&releases, &client).await.unwrap();
        verify_tag_commit(&releases, &client, &tag, &selected.commit).await.unwrap();
        let archive = fetch(&releases, &client, &format!("{ARCHIVES}/{}", selected.commit), LIMIT)
            .await
            .unwrap();
        let dir = tempfile::tempdir().unwrap();
        let identity = extract(&archive, dir.path()).unwrap();
        assert_eq!(identity, ArchiveIdentity { root: format!("omp-noli-{}", selected.commit).into(), commit: Some(selected.commit.clone()) });
        validate_directory(dir.path(), &selected.version).unwrap();
        assert!(!dir.path().join("bridge-active.json").exists());
        eprintln!("OFFICIAL_BRIDGE_VERIFIED {} (stable tag, commit archive and protocol)", selected.version);
    }
}

#[cfg(all(test, unix))]
mod archive_regressions {
    use super::*;

    #[test]
    fn global_pax_and_new_source_modules_are_preserved_safely() {
        let mut builder = tar::Builder::new(Vec::new());
        let comment = b"52 comment=0813a77253752eb14135acfff1bf16d1edaedd66\n";
        let mut header = tar::Header::new_gnu();
        header.set_entry_type(tar::EntryType::XGlobalHeader);
        header.set_size(comment.len() as u64);
        header.set_mode(0o644);
        header.set_cksum();
        builder
            .append_data(&mut header, "pax_global_header", comment.as_slice())
            .unwrap();
        let mut header = tar::Header::new_gnu();
        header.set_size(1);
        header.set_mode(0o644);
        header.set_cksum();
        builder
            .append_data(&mut header, "root/src/future.ts", b"x".as_slice())
            .unwrap();
        let mut gzip = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::fast());
        std::io::Write::write_all(&mut gzip, &builder.into_inner().unwrap()).unwrap();
        let dir = tempfile::tempdir().unwrap();
        let identity = extract(&gzip.finish().unwrap(), dir.path()).unwrap();
        assert_eq!(identity, ArchiveIdentity { root: "root".into(), commit: Some("0813a77253752eb14135acfff1bf16d1edaedd66".into()) });
        assert_eq!(
            std::fs::read(dir.path().join("src/future.ts")).unwrap(),
            b"x"
        );
        assert!(!dir.path().join("pax_global_header").exists());
    }

    #[test]
    fn decompressed_tar_padding_cannot_bypass_expansion_limit() {
        let mut builder = tar::Builder::new(Vec::new());
        let mut header = tar::Header::new_gnu();
        header.set_size(1);
        header.set_mode(0o644);
        header.set_cksum();
        builder
            .append_data(&mut header, "root/file", b"x".as_slice())
            .unwrap();
        let mut bytes = builder.into_inner().unwrap();
        bytes.resize(LIMIT + 4096, 0);
        let mut gzip = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::fast());
        std::io::Write::write_all(&mut gzip, &bytes).unwrap();
        let dir = tempfile::tempdir().unwrap();
        assert!(
            extract(&gzip.finish().unwrap(), dir.path())
                .unwrap_err()
                .contains("decompressed")
        );
    }
}
