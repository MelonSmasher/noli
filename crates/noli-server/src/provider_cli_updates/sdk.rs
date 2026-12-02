//! The official Claude SDK is installed with its selected CLI, never on inference.
//! Read-only update checks verify this same dependency tree so unchanged upstream
//! versions remain explicitly repairable after installed files are lost or changed.
use super::*;
use std::collections::BTreeMap;
use serde_json::json;
use std::time::{SystemTime, UNIX_EPOCH};

const PACKAGE: &str = "@anthropic-ai/claude-agent-sdk";
const MODULE: &str = "sdk/node_modules/@anthropic-ai/claude-agent-sdk/sdk.mjs";
// Coarse filesystem clocks can hide mutations within two seconds of a snapshot.
const RACY_WINDOW: Duration = Duration::from_secs(2);

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub(super) struct Selection {
    pub version: String,
    pub integrity: String,
    /// Includes every installed dependency file, manifest, lock and internal link.
    /// Legacy incomplete identities require an explicit SDK update, never repair.
    #[serde(default)]
    pub tree_sha256: String,
}
#[derive(Debug, Clone)]
pub(super) struct Release {
    pub(super) version: String,
    integrity: String,
    tarball: String,
    digest: [u8; 64],
    peers: BTreeMap<String, String>,
}
impl Release {
    pub(super) fn hash_offer(&self, hash: &mut Sha256) {
        hash_offer_field(hash, &self.version);
        hash_offer_field(hash, &self.integrity);
        // Registry discovery knows the declared dependency requirements, not the
        // realized SDK tree. Installation hashes and verifies the full tree before
        // publication. The ordered map gives this identity a canonical order.
        for (name, range) in &self.peers {
            hash_offer_field(hash, name);
            hash_offer_field(hash, range);
        }
    }
}
// Retain only the adjudicated manifest/result, not a growing 64 MiB packument.
// Every skew check revalidates its ETag; a new CLI cannot reuse another's result.
#[derive(Default)]
pub(super) struct Discovery { known: Mutex<Option<Published>> }
#[derive(Clone)]
struct Published { cli: String, etag: String, result: Result<Release> }


pub(super) async fn discover(cache: &Discovery, releases: &Releases, client: &reqwest::Client, cli: &str, cancel: &CancellationToken) -> Result<Release> {
    let manifest = metadata(releases, client, &format!("{REGISTRY}/{PACKAGE}/latest"), cancel).await?;
    if manifest["claudeCodeVersion"] == cli { return from_metadata(&manifest, cli); }
    // CLI and SDK tags publish independently. Only registry manifests attest
    // compatibility; never derive a version or reuse an unvalidated response.
    let known = cache.known.lock().as_ref().filter(|known| known.cli == cli).cloned();
    let url = format!("{REGISTRY}/{PACKAGE}");
    tokio::select! {
        biased;
        () = cancel.cancelled() => Err("Provider CLI discovery cancelled".into()),
        result = async {
            let response = releases.get_with(client, &url, known.as_ref().map(|known| known.etag.as_str())).await.map_err(|error| error.to_string())?;
            if response.url().as_str() != url { return Err("Unexpected native package response URL".into()); }
            if response.status() == reqwest::StatusCode::NOT_MODIFIED {
                return known.ok_or("Official SDK metadata was not validated before a not-modified response")?.result;
            }
            validate_response(&response, &url)?;
            let etag = response.headers().get(reqwest::header::ETAG).and_then(|etag| etag.to_str().ok())
                .filter(|etag| !etag.is_empty() && etag.len() <= 1024).map(str::to_owned);
            let bytes = crate::release_http::body(&url, response, 64 * 1024 * 1024).await.map_err(|error| error.to_string())?;
            let selected_cli = cli.to_owned();
            let result = blocking(move || {
                let published = serde_json::from_slice(&bytes).map_err(|_| "Invalid native package metadata")?;
                published_compatible(&published, &selected_cli)
            }).await;
            cancelled(cancel)?;
            *cache.known.lock() = etag.map(|etag| Published { cli: cli.to_owned(), etag, result: result.clone() });
            result
        } => result,
    }
}
fn published_compatible(published: &Value, cli: &str) -> Result<Release> {
    if published["name"] != PACKAGE { return Err("Official Claude SDK registry identity mismatch".into()); }
    let versions = published["versions"].as_object().ok_or("Official Claude SDK published versions are absent")?;
    let compatible = versions.iter().filter_map(|(version, manifest)| {
        if manifest["claudeCodeVersion"] != cli || manifest["version"] != version.as_str() { return None; }
        let parsed = semver::Version::parse(version).ok()?;
        (parsed.pre.is_empty() && parsed.build.is_empty()).then_some((parsed, manifest))
    }).max_by(|(left, _), (right, _)| left.cmp(right))
        .ok_or("No published official Claude SDK accompanies the selected CLI; previous selection retained")?;
    from_metadata(compatible.1, cli)
}
fn from_metadata(manifest: &Value, cli: &str) -> Result<Release> {
    let version = manifest["version"].as_str().ok_or("Official Claude SDK version is absent")?;
    stable(version)?;
    if manifest["claudeCodeVersion"] != cli { return Err("Official Claude SDK does not accompany the selected CLI; previous selection retained".into()); }
    let (tarball, integrity, digest) = archive_identity(manifest, PACKAGE, version)?;
    let declared_peers = manifest["peerDependencies"].as_object().ok_or("Official Claude SDK peer dependencies are absent")?;
    let mut peers = BTreeMap::new();
    // No arbitrary git/file/URL dependencies enter the application-owned installer.
    for (name, range) in declared_peers {
        let invalid = "Official Claude SDK dependency requirements need an application update";
        let range = range.as_str().ok_or(invalid)?;
        if !matches!(name.as_str(), "@anthropic-ai/sdk" | "@modelcontextprotocol/sdk" | "zod") || semver::VersionReq::parse(range).is_err() {
            return Err(invalid.into());
        }
        peers.insert(name.clone(), range.to_owned());
    }
    Ok(Release { version: version.into(), integrity, tarball, digest, peers })
}

pub(super) fn changed(selected: Option<&Selection>, release: &Release) -> bool {
    selected.is_none_or(|selected| selected.version != release.version || selected.integrity != release.integrity || selected.tree_sha256.is_empty())
}

pub(super) async fn install(owner: &ProviderClis, runtime: &Path, stage: &Path, release: Release, cancel: &CancellationToken) -> Result<Selection> {
    let root = stage.join("sdk");
    let home = stage.join("sdk-install-home");
    let mut dependencies = release.peers;
    dependencies.insert(PACKAGE.into(), "file:./official-package.tgz".into());
    let manifest = serde_json::to_vec(&json!({"private":true,"dependencies":dependencies})).map_err(|_| "Cannot encode native SDK dependencies")?;
    blocking({ let (root, home) = (root.clone(), home.clone()); move || {
        create_private_dir(&root).map_err(|_| "Cannot prepare native SDK directory")?;
        create_private_dir(&home).map_err(|_| "Cannot prepare native SDK installer profile")?;
        write_atomic(&root.join("package.json"), &manifest, 0o600).map_err(|_| "Cannot persist native SDK dependencies".into())
    }}).await?;
    let client = client()?;
    let response = tokio::select! { biased;
        () = cancel.cancelled() => return Err("Native SDK installation cancelled".into()),
        response = owner.releases.get(&client, &release.tarball) => response.map_err(|e| e.to_string())?,
    };
    validate_response(&response, &release.tarball)?;
    crate::managed_omp::save_npm_archive(response, &root.join("official-package.tgz"), &release.digest, cancel, ARCHIVE_LIMIT).await?;
    let args = ["--no-env-file", "install", "--ignore-scripts", "--no-progress", "--omit=optional", "--registry=https://registry.npmjs.org"];
    command(runtime, &args, &root, &home, cancel, true).await?;
    let stage = stage.to_owned();
    let expected = release.version.clone();
    let token = cancel.clone();
    blocking({ let stage = stage.clone(); move || {
        let manifest = read_json(&stage.join("sdk/node_modules/@anthropic-ai/claude-agent-sdk/package.json"))?;
        if manifest["name"] != PACKAGE || manifest["version"] != expected { return Err("Installed official Claude SDK identity mismatch".into()); }
        cancelled(&token)
    }}).await?;
    // Import-only qualification: no credentials, provider requests or native child.
    let script = "const s=await import('./node_modules/@anthropic-ai/claude-agent-sdk/sdk.mjs');if(typeof s.query!=='function'||typeof s.InMemorySessionStore!=='function')throw Error('missing native session API');await import('@modelcontextprotocol/sdk/server/mcp.js');await import('@modelcontextprotocol/sdk/types.js')";
    command(runtime, &["--no-env-file", "--eval", script], &root, &home, cancel, false).await?;
    blocking(move || std::fs::remove_dir_all(home).map_err(|_| "Cannot remove SDK installer profile".into())).await?;
    let root = stage.join("sdk");
    let token = cancel.clone();
    let tree_sha256 = blocking(move || {
        let snapshot = snapshot(&root, &token)?;
        let digest = tree_digest(&root, &snapshot, &token)?;
        if snapshot != self::snapshot(&root, &token)? { return Err("Installed SDK changed while recording its dependency identity".into()); }
        Ok(digest)
    }).await?;
    Ok(Selection { version: release.version, integrity: release.integrity, tree_sha256 })
}

async fn command(runtime: &Path, args: &[&str], root: &Path, home: &Path, cancel: &CancellationToken, installing: bool) -> Result<()> {
    let mut command = tokio::process::Command::new(runtime);
    command.args(args).current_dir(root).env_clear().env("BUN_BE_BUN", "1")
        .env("HOME", home).env("USERPROFILE", home).env("XDG_CONFIG_HOME", home).env("XDG_CACHE_HOME", home)
        .env("BUN_INSTALL_CACHE_DIR", home.join("cache")).env("TMPDIR", home)
        .stdin(std::process::Stdio::null()).stdout(std::process::Stdio::null()).stderr(std::process::Stdio::null()).kill_on_drop(true);
    #[cfg(windows)]
    for key in ["SystemRoot", "WINDIR", "COMSPEC", "PATHEXT"] { if let Some(value) = std::env::var_os(key) { command.env(key, value); } }
    let mut child = blocking(move || command.spawn().map_err(|_| "Cannot start official SDK installer".into())).await?;
    let validate = |settled| { let root = root.to_owned(); blocking(move || crate::managed_omp::validate_sdk_tree(&root, &root, &mut 0, &mut 0, &mut HashSet::new(), 0, settled)) };
    let work = async {
        loop {
            tokio::select! {
                status = child.wait() => {
                    if !status.map_err(|_| "Native SDK process interrupted")?.success() { return Err("Official SDK installation or capability check failed".into()); }
                    return validate(true).await;
                },
                () = tokio::time::sleep(Duration::from_millis(500)), if installing => validate(false).await?,
            }
        }
    };
    let result = tokio::select! { biased;
        () = cancel.cancelled() => Err("Native SDK installation cancelled".into()),
        result = tokio::time::timeout(Duration::from_secs(if installing { 600 } else { 60 }), work) => result.unwrap_or_else(|_| Err("Native SDK process timed out".into())),
    };
    if result.is_err() { let _ = child.kill().await; let _ = child.wait().await; }
    result
}

#[derive(Default)]
pub(super) struct Verifier {
    known: Mutex<VecDeque<Arc<VerifiedTree>>>,
    #[cfg(test)]
    hashes: std::sync::atomic::AtomicUsize,
    #[cfg(test)]
    snapshots: std::sync::atomic::AtomicUsize,
}
// Cached entry paths are absolute; fresh snapshots remain relative for hashing.
struct VerifiedTree { root: PathBuf, digest: String, entries: Vec<TreeEntry>, racy: bool }
#[derive(Debug, PartialEq, Eq)]
struct TreeEntry { path: PathBuf, stamp: noli_platform::fs::Stamp, kind: EntryKind }
#[derive(Debug, PartialEq, Eq)]
enum EntryKind { Directory, File, Link(PathBuf) }
impl Verifier {
    fn snapshot(&self, root: &Path, cancel: &CancellationToken) -> Result<Vec<TreeEntry>> {
        #[cfg(test)]
        self.snapshots.fetch_add(1, Ordering::Relaxed);
        snapshot(root, cancel)
    }
    /// Blocking-pool only. Warm checks stat every retained entry (including
    /// directories) so edits, new files and links fail closed. Trees with any
    /// modified/change time within two seconds before the snapshot (or later)
    /// are re-enumerated and rehashed; older unchanged trees are only statted.
    pub(super) fn module(&self, release: &Path, selected: &Selection, cancel: &CancellationToken) -> Result<PathBuf> {
        if selected.tree_sha256.is_empty() { return Err("Update Claude Code explicitly to record its complete SDK dependency identity".into()); }
        cancelled(cancel)?;
        let root = release.join("sdk");
        regular_ancestors(release, &root.join("node_modules"))?;
        let known = {
            let mut known = self.known.lock();
            known.iter().position(|known| known.root == root && known.digest == selected.tree_sha256).map(|index| {
                let tree = known.remove(index).expect("verified SDK entry");
                known.push_back(tree.clone());
                tree
            })
        };
        if let Some(known) = known {
            if unchanged(&known, cancel)? { return Ok(release.join(MODULE)); }
        }
        let verified_at = SystemTime::now();
        let entries = self.snapshot(&root, cancel)?;
        #[cfg(test)]
        self.hashes.fetch_add(1, Ordering::Relaxed);
        if tree_digest(&root, &entries, cancel)? != selected.tree_sha256 || entries != self.snapshot(&root, cancel)? {
            return Err("Selected official SDK dependency tree no longer matches its installed identity".into());
        }
        let path = release.join(MODULE);
        regular_stamp(&path)?;
        regular_stamp(&root.join("bun.lock"))?;
        let verified_at = match verified_at.duration_since(UNIX_EPOCH) {
            Ok(time) => time.as_nanos() as i128,
            Err(error) => -(error.duration().as_nanos() as i128),
        };
        let racy_since = verified_at - RACY_WINDOW.as_nanos() as i128;
        let racy = entries.iter().any(|entry| [entry.stamp.modified, entry.stamp.changed].into_iter().any(|(seconds, nanos)| {
            i128::from(seconds) * 1_000_000_000 + i128::from(nanos) >= racy_since
        }));
        let entries = entries.into_iter().map(|mut entry| { entry.path = root.join(entry.path); entry }).collect();
        let mut known = self.known.lock();
        known.retain(|known| known.root != root);
        if known.len() == VERIFIED_RELEASE_LIMIT { known.pop_front(); }
        known.push_back(Arc::new(VerifiedTree { root, digest: selected.tree_sha256.clone(), entries, racy }));
        Ok(path)
    }
}
fn unchanged(known: &VerifiedTree, cancel: &CancellationToken) -> Result<bool> {
    if known.racy { return Ok(false); }
    for entry in &known.entries {
        cancelled(cancel)?;
        let path = &entry.path;
        let metadata = std::fs::symlink_metadata(path).map_err(|_| "Selected SDK dependency is missing")?;
        let stamp = noli_platform::fs::Stamp::with_metadata(path, &metadata, false).map_err(|_| "Cannot inspect selected SDK dependency")?;
        let same_kind = match &entry.kind {
            EntryKind::Directory => metadata.is_dir() && !metadata.file_type().is_symlink(),
            EntryKind::File => metadata.is_file() && !metadata.file_type().is_symlink(),
            // Retargeting changes the link's status stamp, just as file edits do.
            EntryKind::Link(_) => metadata.file_type().is_symlink(),
        };
        if stamp != entry.stamp || !same_kind { return Ok(false); }
    }
    Ok(true)
}
fn snapshot(root: &Path, cancel: &CancellationToken) -> Result<Vec<TreeEntry>> {
    let canonical = std::fs::canonicalize(root).map_err(|_| "Selected SDK dependency tree is missing")?;
    let mut entries = Vec::new();
    walk(root, root, &canonical, &mut entries, &mut 0, 0, cancel)?;
    entries.sort_unstable_by(|a, b| a.path.cmp(&b.path));
    Ok(entries)
}
fn walk(root: &Path, path: &Path, canonical: &Path, entries: &mut Vec<TreeEntry>, bytes: &mut u64, depth: usize, cancel: &CancellationToken) -> Result<()> {
    cancelled(cancel)?;
    if entries.len() >= 100_000 || depth > 128 { return Err("Selected SDK dependency tree exceeds entry limit".into()); }
    let metadata = std::fs::symlink_metadata(path).map_err(|_| "Selected SDK dependency is missing")?;
    let stamp = noli_platform::fs::Stamp::with_metadata(path, &metadata, false).map_err(|_| "Cannot inspect selected SDK dependency")?;
    let kind = if metadata.file_type().is_symlink() {
        let target = std::fs::canonicalize(path).map_err(|_| "Selected SDK has a broken dependency link")?;
        if !target.starts_with(canonical) || path == root { return Err("Selected SDK dependency link escapes its installation".into()); }
        EntryKind::Link(std::fs::read_link(path).map_err(|_| "Cannot inspect selected SDK dependency link")?)
    } else if metadata.is_dir() { EntryKind::Directory }
    else if metadata.is_file() {
        *bytes = bytes.checked_add(metadata.len()).ok_or("SDK dependency size overflow")?;
        if *bytes > TREE_LIMIT || metadata.len() > FILE_LIMIT { return Err("Selected SDK dependency tree exceeds size limit".into()); }
        EntryKind::File
    } else { return Err("Selected SDK dependency tree contains a special file".into()); };
    let directory = matches!(kind, EntryKind::Directory);
    entries.push(TreeEntry { path: path.strip_prefix(root).map_err(|_| "SDK dependency escapes installation")?.to_owned(), stamp, kind });
    if directory {
        for entry in std::fs::read_dir(path).map_err(|_| "Cannot enumerate selected SDK dependencies")? {
            walk(root, &entry.map_err(|_| "Cannot enumerate selected SDK dependency")?.path(), canonical, entries, bytes, depth + 1, cancel)?;
        }
    }
    Ok(())
}
fn tree_digest(root: &Path, entries: &[TreeEntry], cancel: &CancellationToken) -> Result<String> {
    let mut digest = Sha256::new();
    for entry in entries {
        cancelled(cancel)?;
        let path = entry.path.to_str().ok_or("Non-UTF-8 SDK dependency path")?.replace('\\', "/");
        digest.update((path.len() as u64).to_le_bytes()); digest.update(path.as_bytes());
        match &entry.kind {
            EntryKind::Directory => digest.update([0]),
            EntryKind::File => { digest.update([1]); digest.update(digest_file(&root.join(&entry.path), cancel)?.as_bytes()); }
            EntryKind::Link(target) => {
                digest.update([2]);
                let target = target.to_str().ok_or("Non-UTF-8 SDK dependency link")?;
                digest.update((target.len() as u64).to_le_bytes()); digest.update(target.as_bytes());
            }
        }
    }
    Ok(digest.finalize().iter().map(|byte| format!("{byte:02x}")).collect())
}

#[cfg(test)]
mod tests {
    use super::*;
    #[tokio::test]
    async fn adversarial_published_compatible_sdk_survives_independent_latest_publication() {
        let releases = Releases::default();
        let mut compatible = super::super::tests::metadata_fixture(PACKAGE, "0.3.327", b"published compatible SDK");
        compatible["claudeCodeVersion"] = json!("2.1.327");
        compatible["peerDependencies"] = json!({"@modelcontextprotocol/sdk":"^1.29.0", "zod":"^4.0.0"});
        let mut latest = super::super::tests::metadata_fixture(PACKAGE, "0.3.328", b"next independently published SDK");
        latest["claudeCodeVersion"] = json!("2.1.328");
        latest["peerDependencies"] = compatible["peerDependencies"].clone();
        releases.script(&format!("{REGISTRY}/{PACKAGE}/latest"), crate::release_http::Reply::ok(serde_json::to_vec(&latest).unwrap()));
        releases.script(&format!("{REGISTRY}/{PACKAGE}"), crate::release_http::Reply::ok(serde_json::to_vec(&json!({
            "name": PACKAGE, "dist-tags": {"latest": "0.3.328"},
            "versions": {"0.3.327": compatible, "0.3.328": latest}
        })).unwrap()));
        let selected = discover(&Discovery::default(), &releases, &client().unwrap(), "2.1.327", &CancellationToken::new()).await
            .expect("an actually published SDK declaring the selected CLI remains installable");
        assert_eq!(selected.version, "0.3.327");
        assert_eq!(releases.requests(&selected.tarball), 0, "discovery must not install");
    }

    #[tokio::test]
    async fn adversarial_unpublished_compatible_sdk_is_not_guessed() {
        let releases = Releases::default();
        let mut latest = super::super::tests::metadata_fixture(PACKAGE, "0.3.328", b"SDK");
        latest["claudeCodeVersion"] = json!("2.1.328");
        latest["peerDependencies"] = json!({"zod":"^4.0.0"});
        releases.script(&format!("{REGISTRY}/{PACKAGE}/latest"), crate::release_http::Reply::ok(serde_json::to_vec(&latest).unwrap()));
        releases.script(&format!("{REGISTRY}/{PACKAGE}"), crate::release_http::Reply::ok(serde_json::to_vec(&json!({"name":PACKAGE,"versions":{"0.3.328":latest}})).unwrap()));
        assert!(discover(&Discovery::default(), &releases, &client().unwrap(), "2.1.329", &CancellationToken::new()).await.is_err());
        assert_eq!(releases.requests(&format!("{REGISTRY}/{PACKAGE}/0.3.329")), 0);
    }

    #[test]
    fn sdk_selection_requires_matching_official_cli_and_registry_dependencies() {
        let mut manifest = super::super::tests::metadata_fixture(PACKAGE, "0.3.327", b"sdk");
        manifest["claudeCodeVersion"] = json!("2.1.327");
        manifest["peerDependencies"] = json!({"@modelcontextprotocol/sdk":"^1.29.0","zod":"^4.0.0"});
        assert!(from_metadata(&manifest, "2.1.327").is_ok());
        assert!(from_metadata(&manifest, "2.1.328").is_err());
        manifest["peerDependencies"]["zod"] = json!("https://example.invalid/package.tgz");
        assert!(from_metadata(&manifest, "2.1.327").is_err());
    }

    #[test]
    fn provider_cli_offer_fingerprints_exact_same_version_sdk_candidates() {
        use super::super::tests::{metadata_fixture, script_metadata};
        let data = tempfile::tempdir().unwrap();
        let clis = ProviderClis::new(data.path());
        let kind = Kind::Claude;
        let mut release = script_metadata(&clis, kind, "2.1.327", b"CLI");
        let candidate = |version: &str, bytes: &[u8], peers: Value| {
            let mut manifest = metadata_fixture(PACKAGE, version, bytes);
            manifest["claudeCodeVersion"] = json!("2.1.327");
            manifest["peerDependencies"] = peers;
            from_metadata(&manifest, "2.1.327").unwrap()
        };
        let peers = json!({"@modelcontextprotocol/sdk":"^1.29.0","zod":"^4.0.0"});
        release.sdk = Some(candidate("0.3.327", b"SDK", peers.clone()));
        let first = release.offer(kind);
        assert_eq!(first.version, "2.1.327");
        assert_eq!(first.sdk_version.as_deref(), Some("0.3.327"));
        assert!(first.id.len() == 32 && first.id.bytes().all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b)));
        release.sdk = Some(candidate("0.3.327", b"SDK", json!({"zod":"^4.0.0","@modelcontextprotocol/sdk":"^1.29.0"})));
        assert_eq!(release.offer(kind), first);
        for sdk in [candidate("0.3.328", b"SDK", peers.clone()), candidate("0.3.327", b"new archive", peers),
            candidate("0.3.327", b"SDK", json!({"@modelcontextprotocol/sdk":"^1.30.0","zod":"^4.0.0"}))] {
            release.sdk = Some(sdk);
            let offer = release.offer(kind);
            assert_eq!(offer.version, first.version);
            assert_ne!(offer.id, first.id);
        }
    }
    fn installed_fixture(release: &Path) -> (Selection, PathBuf) {
        let root = release.join("sdk");
        let module = release.join(MODULE);
        let dependency = root.join("node_modules/@modelcontextprotocol/sdk/dist/esm/server/mcp.js");
        create_private_dir(module.parent().unwrap()).unwrap();
        create_private_dir(dependency.parent().unwrap()).unwrap();
        std::fs::write(&module, b"export const query = () => {}; ").unwrap();
        std::fs::write(root.join("bun.lock"), b"immutable lock fixture").unwrap();
        std::fs::write(&dependency, b"export class McpServer {};").unwrap();
        let token = CancellationToken::new();
        let tree_sha256 = tree_digest(&root, &snapshot(&root, &token).unwrap(), &token).unwrap();
        (Selection { version: "0.3.327".into(), integrity: "fixture".into(), tree_sha256 }, dependency)
    }
    #[test]
    fn round2_unchanged_sdk_verification_does_not_enumerate_again() {
        let data = tempfile::tempdir().unwrap();
        let (selected, _) = installed_fixture(data.path());
        let verifier = Verifier::default();
        let token = CancellationToken::new();
        std::thread::sleep(RACY_WINDOW + Duration::from_millis(100));
        verifier.module(data.path(), &selected, &token).unwrap();
        let snapshots = verifier.snapshots.load(Ordering::Relaxed);
        for _ in 0..4 { verifier.module(data.path(), &selected, &token).unwrap(); }
        assert_eq!(verifier.snapshots.load(Ordering::Relaxed), snapshots, "unchanged invoke checks must stat retained entries, not enumerate and rebuild the SDK tree");
        std::fs::write(data.path().join("sdk/new-unverified-file"), b"injected").unwrap();
        assert!(verifier.module(data.path(), &selected, &token).is_err(), "directory mutations still require complete fail-closed identity verification");
    }

    #[test]
    fn racy_sdk_verification_never_trusts_stamps() {
        let data = tempfile::tempdir().unwrap();
        let (selected, _) = installed_fixture(data.path());
        let verifier = Verifier::default();
        let token = CancellationToken::new();
        verifier.module(data.path(), &selected, &token).unwrap();
        let known = verifier.known.lock().back().unwrap().clone();
        assert!(known.racy);
        assert!(!unchanged(&known, &token).unwrap(), "even matching stamps must not authorize a racy tree");
        let snapshots = verifier.snapshots.load(Ordering::Relaxed);
        let hashes = verifier.hashes.load(Ordering::Relaxed);
        std::fs::write(data.path().join("sdk/new-unverified-file"), b"injected").unwrap();
        assert!(verifier.module(data.path(), &selected, &token).is_err(), "a racy tree must reject an injected file regardless of timestamp granularity");
        assert_eq!(verifier.snapshots.load(Ordering::Relaxed), snapshots + 1, "the injected tree must be re-enumerated");
        assert_eq!(verifier.hashes.load(Ordering::Relaxed), hashes + 1, "the injected tree must be rehashed");
    }

    #[test]
    fn round2_alternating_sdk_release_verification_does_not_rehash() {
        let data = tempfile::tempdir().unwrap();
        let old = data.path().join("old");
        let current = data.path().join("current");
        let (old_selection, old_dependency) = installed_fixture(&old);
        let (current_selection, current_dependency) = installed_fixture(&current);
        let verifier = Verifier::default();
        let token = CancellationToken::new();
        std::thread::sleep(RACY_WINDOW + Duration::from_millis(100));
        verifier.module(&old, &old_selection, &token).unwrap();
        verifier.module(&current, &current_selection, &token).unwrap();
        let hashes = verifier.hashes.load(Ordering::Relaxed);
        for _ in 0..4 {
            verifier.module(&old, &old_selection, &token).unwrap();
            verifier.module(&current, &current_selection, &token).unwrap();
        }
        assert_eq!(verifier.hashes.load(Ordering::Relaxed), hashes, "alternating intact old/current SDKs must not read dependency bytes again");
        for (release, selected, dependency) in [(&old, &old_selection, old_dependency), (&current, &current_selection, current_dependency)] {
            std::fs::write(dependency, b"tampered SDK dependency").unwrap();
            assert!(verifier.module(release, selected, &token).is_err());
        }
    }

    #[tokio::test]
    async fn round2_sdk_version_skew_revalidates_packument_without_redownloading() {
        let data = tempfile::tempdir().unwrap();
        let clis = ProviderClis::new(data.path());
        let archive = super::super::tests::native_archive(Kind::Claude, "2.1.327", "2.1.327 (Claude Code)");
        super::super::tests::script_metadata(&clis, Kind::Claude, "2.1.327", &archive);
        let mut compatible = super::super::tests::metadata_fixture(PACKAGE, "0.3.327", b"compatible SDK");
        compatible["claudeCodeVersion"] = json!("2.1.327");
        compatible["peerDependencies"] = json!({"zod":"^4.0.0"});
        let mut latest = super::super::tests::metadata_fixture(PACKAGE, "0.3.328", b"latest SDK");
        latest["claudeCodeVersion"] = json!("2.1.328");
        latest["peerDependencies"] = compatible["peerDependencies"].clone();
        let latest_url = format!("{REGISTRY}/{PACKAGE}/latest");
        let packument_url = format!("{REGISTRY}/{PACKAGE}");
        clis.releases.script(&latest_url, crate::release_http::Reply::ok(serde_json::to_vec(&latest).unwrap()));
        let mut published = crate::release_http::Reply::ok(serde_json::to_vec(&json!({"name":PACKAGE,"versions":{"0.3.327":compatible,"0.3.328":latest}})).unwrap());
        published.headers.push(("etag".into(), "\"sdk-packument-1\"".into()));
        clis.releases.push(&packument_url, published);
        clis.releases.script(&packument_url, crate::release_http::Reply::status(304, &[]));
        let token = CancellationToken::new();
        assert_eq!(clis.discover(Kind::Claude, &token).await.unwrap().sdk.unwrap().version, "0.3.327");
        assert_eq!(clis.discover(Kind::Claude, &token).await.expect("304 must reuse only the validated compatible manifest").sdk.unwrap().version, "0.3.327");
        assert_eq!(clis.releases.validators(&packument_url), vec![None, Some("\"sdk-packument-1\"".into())]);
        assert_eq!(clis.releases.requests(&format!("{REGISTRY}/{PACKAGE}/-/claude-agent-sdk-0.3.327.tgz")), 0);
    }

    #[test]
    fn round2_sdk_verification_cache_is_bounded_and_keeps_recent_hits() {
        let data = tempfile::tempdir().unwrap();
        let verifier = Verifier::default();
        let token = CancellationToken::new();
        let mut last = None;
        for index in 0..VERIFIED_RELEASE_LIMIT + 2 {
            let root = data.path().join(format!("release-{index}"));
            let (selected, _) = installed_fixture(&root);
            if index == VERIFIED_RELEASE_LIMIT + 1 { std::thread::sleep(RACY_WINDOW + Duration::from_millis(100)); }
            verifier.module(&root, &selected, &token).unwrap();
            assert!(verifier.known.lock().len() <= VERIFIED_RELEASE_LIMIT);
            last = Some((root, selected));
        }
        let hashes = verifier.hashes.load(Ordering::Relaxed);
        let snapshots = verifier.snapshots.load(Ordering::Relaxed);
        let (root, selected) = last.unwrap();
        verifier.module(&root, &selected, &token).unwrap();
        assert_eq!(verifier.hashes.load(Ordering::Relaxed), hashes);
        assert_eq!(verifier.snapshots.load(Ordering::Relaxed), snapshots);
    }

    #[tokio::test]
    async fn round2_sdk_conditional_metadata_never_hides_upstream_changes_or_errors() {
        let releases = Releases::default();
        let cache = Discovery::default();
        let client = client().unwrap();
        let token = CancellationToken::new();
        let mut compatible = super::super::tests::metadata_fixture(PACKAGE, "0.3.327", b"compatible SDK");
        compatible["claudeCodeVersion"] = json!("2.1.327");
        compatible["peerDependencies"] = json!({"zod":"^4.0.0"});
        let mut latest = super::super::tests::metadata_fixture(PACKAGE, "0.3.329", b"latest SDK");
        latest["claudeCodeVersion"] = json!("2.1.329");
        latest["peerDependencies"] = compatible["peerDependencies"].clone();
        releases.script(&format!("{REGISTRY}/{PACKAGE}/latest"), crate::release_http::Reply::ok(serde_json::to_vec(&latest).unwrap()));
        let url = format!("{REGISTRY}/{PACKAGE}");
        let published = |manifest: &Value, etag: &str| {
            let versions = serde_json::Map::from_iter([(manifest["version"].as_str().unwrap().to_owned(), manifest.clone())]);
            let mut reply = crate::release_http::Reply::ok(serde_json::to_vec(&json!({"name":PACKAGE,"versions":versions})).unwrap());
            reply.headers.push(("etag".into(), etag.into()));
            reply
        };
        releases.script(&url, published(&compatible, "\"one\""));
        assert_eq!(discover(&cache, &releases, &client, "2.1.327", &token).await.unwrap().version, "0.3.327");
        let mut newer = compatible.clone();
        newer["version"] = json!("0.3.328");
        newer["dist"] = super::super::tests::metadata_fixture(PACKAGE, "0.3.328", b"new compatible SDK")["dist"].clone();
        releases.script(&url, published(&newer, "\"two\""));
        assert_eq!(discover(&cache, &releases, &client, "2.1.327", &token).await.unwrap().version, "0.3.328");
        releases.script(&url, crate::release_http::Reply::status(503, &[]));
        assert!(discover(&cache, &releases, &client, "2.1.327", &token).await.is_err(), "a cached manifest never masks a failed revalidation");
        releases.script(&url, crate::release_http::Reply::status(304, &[]));
        assert!(discover(&cache, &releases, &client, "2.1.326", &token).await.is_err(), "another CLI cannot inherit a validated compatible result");
        assert_eq!(releases.validators(&url), vec![None, Some("\"one\"".into()), Some("\"two\"".into()), None]);
        assert!(discover(&Discovery::default(), &releases, &client, "2.1.327", &token).await.is_err(), "an unsolicited 304 never authorizes metadata");
    }

    #[cfg(unix)]
    #[test]
    fn round2_cached_sdk_immediately_detects_structural_tampering() {
        for mutation in ["added-directory", "removed-file", "retargeted-link", "linked-ancestor", "linked-root"] {
            let data = tempfile::tempdir().unwrap();
            let release = data.path().join("release");
            let (mut selected, dependency) = installed_fixture(&release);
            let root = release.join("sdk");
            let link = root.join("internal-link");
            std::os::unix::fs::symlink("node_modules/@anthropic-ai/claude-agent-sdk/sdk.mjs", &link).unwrap();
            let token = CancellationToken::new();
            selected.tree_sha256 = tree_digest(&root, &snapshot(&root, &token).unwrap(), &token).unwrap();
            let verifier = Verifier::default();
            verifier.module(&release, &selected, &token).unwrap();
            match mutation {
                "added-directory" => std::fs::create_dir(root.join("injected-directory")).unwrap(),
                "removed-file" => std::fs::remove_file(&dependency).unwrap(),
                "retargeted-link" => {
                    std::fs::remove_file(&link).unwrap();
                    std::os::unix::fs::symlink("node_modules/@modelcontextprotocol/sdk/dist/esm/server/mcp.js", &link).unwrap();
                }
                "linked-ancestor" => {
                    let outside = data.path().join("outside-node_modules");
                    std::fs::rename(root.join("node_modules"), &outside).unwrap();
                    std::os::unix::fs::symlink(outside, root.join("node_modules")).unwrap();
                }
                "linked-root" => {
                    let outside = data.path().join("outside-sdk");
                    std::fs::rename(&root, &outside).unwrap();
                    std::os::unix::fs::symlink(outside, &root).unwrap();
                }
                _ => unreachable!(),
            }
            assert!(verifier.module(&release, &selected, &token).is_err(), "warm verification must reject {mutation} before returning its module");
            assert!(Verifier::default().module(&release, &selected, &token).is_err(), "fresh verification must reject {mutation}");
        }
    }

    #[test]
    fn adversarial_warm_sdk_dependency_mutation_preserves_pin_and_fails_closed() {
        let data = tempfile::tempdir().unwrap();
        let (selected, dependency) = installed_fixture(data.path());
        let token = CancellationToken::new();
        let verifier = Verifier::default();
        let module = verifier.module(data.path(), &selected, &token).unwrap();
        let module_before = std::fs::read(&module).unwrap();
        std::fs::write(dependency, b"throw Error('changed after initial native launch');").unwrap();
        assert!(verifier.module(data.path(), &selected, &token).is_err());
        assert_eq!(std::fs::read(module).unwrap(), module_before);
        assert_eq!(selected.version, "0.3.327", "integrity failure never changes a warm pin");
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn adversarial_retained_runtime_rechecks_sdk_dependencies_without_resolving_latest() {
        use noli_gateway::provider::native_cli::NativeRuntimeResolver;
        let data = tempfile::tempdir().unwrap();
        crate::managed_omp::seed_fixture(data.path());
        let clis = ProviderClis::new(data.path());
        let token = CancellationToken::new();
        let kind = Kind::Claude;
        let archive = super::super::tests::native_archive(kind, "2.1.327", "2.1.327 (Claude Code)");
        let release = super::super::tests::script_metadata(&clis, kind, "2.1.327", &archive);
        create_private_dir(&clis.root(kind).join("releases")).unwrap();
        let stage = tempfile::tempdir_in(clis.root(kind)).unwrap();
        std::fs::write(stage.path().join("native.tgz"), archive).unwrap();
        let mut candidate = prepare_candidate(Staging { path:stage.keep() }, kind, release, &token).unwrap();
        let (sdk, dependency) = installed_fixture(candidate.staging.path());
        let relative_dependency = dependency.strip_prefix(candidate.staging.path()).unwrap().to_owned();
        candidate.selected.sdk = Some(sdk);
        write_atomic(&candidate.staging.path().join("provenance.json"), &serde_json::to_vec(&candidate.selected).unwrap(), 0o600).unwrap();
        let selected = publish(&clis.root(kind), candidate, &token).unwrap();
        let pinned = clis.resolve(noli_gateway::ProviderFamily::Anthropic, &token).await.unwrap();
        clis.verify(noli_gateway::ProviderFamily::Anthropic, &pinned, &token).await.unwrap();
        let record = std::fs::read(clis.root(kind).join("active.json")).unwrap();
        let requests = clis.releases.requested();
        std::fs::write(clis.root(kind).join("releases").join(&selected.release).join(relative_dependency), b"changed dependency").unwrap();
        assert!(clis.verify(noli_gateway::ProviderFamily::Anthropic, &pinned, &token).await.is_err());
        assert_eq!(std::fs::read(clis.root(kind).join("active.json")).unwrap(), record);
        assert_eq!(clis.releases.requested(), requests, "warm verification performs no registry discovery or repair");
    }

    #[test]
    fn imported_dependency_tampering_fails_with_unchanged_entrypoint_and_lock() {
        let data = tempfile::tempdir().unwrap();
        let (selected, dependency) = installed_fixture(data.path());
        let verifier = Verifier::default();
        let token = CancellationToken::new();
        std::thread::sleep(RACY_WINDOW + Duration::from_millis(100));
        let module = verifier.module(data.path(), &selected, &token).unwrap();
        let entry_before = digest_file(&module, &token).unwrap();
        let lock_before = digest_file(&data.path().join("sdk/bun.lock"), &token).unwrap();
        // Both warm cache and fresh resolver/restart must enforce the closure.
        verifier.module(data.path(), &selected, &token).unwrap();
        assert_eq!(verifier.hashes.load(Ordering::Relaxed), 1, "unchanged dependency tree must not be rehashed");
        std::fs::write(dependency, b"throw Error('tampered dependency');").unwrap();
        assert!(verifier.module(data.path(), &selected, &token).is_err());
        assert!(Verifier::default().module(data.path(), &selected, &token).is_err());
        assert_eq!(digest_file(&module, &token).unwrap(), entry_before);
        assert_eq!(digest_file(&data.path().join("sdk/bun.lock"), &token).unwrap(), lock_before);
    }
    #[test]
    fn removed_dependency_never_accepts_ancestor_canary() {
        let data = tempfile::tempdir().unwrap();
        let release = data.path().join("release");
        let (selected, dependency) = installed_fixture(&release);
        let verifier = Verifier::default();
        let token = CancellationToken::new();
        verifier.module(&release, &selected, &token).unwrap();
        let ancestor = data.path().join("node_modules/@modelcontextprotocol/sdk/dist/esm/server/mcp.js");
        create_private_dir(ancestor.parent().unwrap()).unwrap();
        std::fs::write(&ancestor, b"throw Error('ancestor dependency must never execute');").unwrap();
        std::fs::remove_file(dependency).unwrap();
        assert!(verifier.module(&release, &selected, &token).is_err());
        assert!(Verifier::default().module(&release, &selected, &token).is_err());
        assert!(ancestor.is_file());
    }
    #[test]
    fn legacy_sdk_identity_requires_explicit_update() {
        let data = tempfile::tempdir().unwrap();
        let (mut selected, _) = installed_fixture(data.path());
        selected.tree_sha256.clear();
        assert!(Verifier::default().module(data.path(), &selected, &CancellationToken::new()).is_err());
    }
    #[cfg(unix)]
    #[tokio::test]
    async fn same_cli_sdk_repairs_are_offered_and_publish_a_verified_new_selection() {
        for change in ["legacy", "version", "integrity", "missing", "unchanged"] {
            let data = tempfile::tempdir().unwrap();
            let clis = ProviderClis::new(data.path());
            let kind = Kind::Claude;
            let token = CancellationToken::new();
            let archive = super::super::tests::native_archive(kind, "1.2.3", "1.2.3 (Claude Code)");
            let mut release = super::super::tests::script_metadata(&clis, kind, "1.2.3", &archive);
            let mut manifest = super::super::tests::metadata_fixture(PACKAGE, "0.3.327", b"sdk");
            manifest["claudeCodeVersion"] = json!("1.2.3");
            manifest["peerDependencies"] = json!({"@modelcontextprotocol/sdk":"^1.29.0"});
            let sdk_release = from_metadata(&manifest, "1.2.3").unwrap();
            release.sdk = Some(sdk_release.clone());
            create_private_dir(&clis.root(kind).join("releases")).unwrap();
            let make_candidate = || {
                let stage = tempfile::tempdir_in(clis.root(kind)).unwrap();
                std::fs::write(stage.path().join("native.tgz"), &archive).unwrap();
                let mut candidate = prepare_candidate(Staging { path: stage.keep() }, kind, release.clone(), &token).unwrap();
                let (mut sdk, _) = installed_fixture(candidate.staging.path());
                sdk.version = sdk_release.version.clone(); sdk.integrity = sdk_release.integrity.clone();
                candidate.selected.sdk = Some(sdk);
                candidate
            };
            let mut previous = make_candidate();
            match change {
                "legacy" => previous.selected.sdk.as_mut().unwrap().tree_sha256.clear(),
                "version" => previous.selected.sdk.as_mut().unwrap().version = "0.3.326".into(),
                "integrity" => previous.selected.sdk.as_mut().unwrap().integrity = "previous-integrity".into(),
                "missing" => previous.selected.sdk = None,
                "unchanged" => {},
                _ => unreachable!(),
            }
            write_atomic(&previous.staging.path().join("provenance.json"), &serde_json::to_vec(&previous.selected).unwrap(), 0o600).unwrap();
            let previous = publish(&clis.root(kind), previous, &token).unwrap();
            let before = std::fs::read(clis.root(kind).join("active.json")).unwrap();
            let mut state = ui::OmpUpdate { current_version: Some(previous.version.clone()), ..Default::default() };
            record_discovery(&mut state, needs_release(Some(&previous), &release).then(|| release.offer(kind)), false);
            assert!(state.checked_ms.is_some());
            assert_eq!(std::fs::read(clis.root(kind).join("active.json")).unwrap(), before, "check must not mutate selected identity");
            if change == "unchanged" {
                assert_eq!(state.available_version, None);
                assert_eq!(state.offer, None);
                assert!(!needs_release(Some(&previous), &release));
                continue;
            }
            assert_eq!(state.available_version.as_deref(), Some("1.2.3"), "{change}");
            assert_eq!(state.offer, Some(release.offer(kind)));
            assert!(needs_release(Some(&previous), &release));
            // Exercise the install's real candidate verification/publication
            // boundary without running an external dependency installer in CI.
            let candidate = make_candidate();
            version_smoke(&candidate.staging.path().join("package").join(&candidate.selected.executable), kind, "1.2.3", candidate.staging.path(), &token).await.unwrap();
            std::fs::remove_dir_all(candidate.staging.path().join("smoke-home")).unwrap();
            Verifier::default().module(candidate.staging.path(), candidate.selected.sdk.as_ref().unwrap(), &token).unwrap();
            write_atomic(&candidate.staging.path().join("provenance.json"), &serde_json::to_vec(&candidate.selected).unwrap(), 0o600).unwrap();
            let installed = publish(&clis.root(kind), candidate, &token).unwrap();
            assert_ne!(installed.release, previous.release);
            assert_eq!(installed.version, previous.version);
            let root = clis.root(kind).join("releases").join(&installed.release);
            Verifier::default().module(&root, installed.sdk.as_ref().unwrap(), &token).unwrap();
            assert_eq!(read_selection(&clis.root(kind), kind, &token).unwrap(), Some(installed.clone()));
            record_discovery(&mut state, needs_release(Some(&installed), &release).then(|| release.offer(kind)), true);
            assert_eq!(state.available_version, None);
        }
    }
    #[cfg(unix)]
    #[tokio::test]
    async fn damaged_selected_sdk_remains_fail_closed_and_explicitly_repairable() {
        use noli_gateway::provider::native_cli::NativeRuntimeResolver;
        for mutation in ["missing", "tampered"] {
            for restart in [false, true] {
                let data = tempfile::tempdir().unwrap();
                let mut clis = ProviderClis::new(data.path());
                let kind = Kind::Claude;
                let token = CancellationToken::new();
                let archive = super::super::tests::native_archive(kind, "1.2.3", "1.2.3 (Claude Code)");
                let mut manifest = super::super::tests::metadata_fixture(PACKAGE, "0.3.327", b"sdk");
                manifest["claudeCodeVersion"] = json!("1.2.3");
                manifest["peerDependencies"] = json!({"@modelcontextprotocol/sdk":"^1.29.0"});
                let script = |clis: &ProviderClis| {
                    let mut release = super::super::tests::script_metadata(clis, kind, "1.2.3", &archive);
                    clis.releases.script(&format!("{REGISTRY}/{PACKAGE}/latest"), crate::release_http::Reply::ok(serde_json::to_vec(&manifest).unwrap()));
                    release.sdk = Some(from_metadata(&manifest, "1.2.3").unwrap());
                    release
                };
                let make_candidate = |clis: &ProviderClis, release: &super::super::Release| {
                    let stage = tempfile::tempdir_in(clis.root(kind)).unwrap();
                    std::fs::write(stage.path().join("native.tgz"), &archive).unwrap();
                    let mut candidate = prepare_candidate(Staging { path: stage.keep() }, kind, release.clone(), &token).unwrap();
                    let (mut sdk, _) = installed_fixture(candidate.staging.path());
                    sdk.integrity = release.sdk.as_ref().unwrap().integrity.clone();
                    candidate.selected.sdk = Some(sdk);
                    write_atomic(&candidate.staging.path().join("provenance.json"), &serde_json::to_vec(&candidate.selected).unwrap(), 0o600).unwrap();
                    candidate
                };
                create_private_dir(&clis.root(kind).join("releases")).unwrap();
                let release = script(&clis);
                let candidate = make_candidate(&clis, &release);
                verify_candidate(&candidate, &token).unwrap();
                let previous = publish(&clis.root(kind), candidate, &token).unwrap();
                crate::managed_omp::seed_fixture(data.path());
                let runtime = clis.resolve(noli_gateway::ProviderFamily::Anthropic, &token).await.unwrap();
                let entry_before = digest_file(runtime.sdk_module.as_ref().unwrap(), &token).unwrap();
                let old_release = clis.root(kind).join("releases").join(&previous.release);
                let sdk_root = old_release.join("sdk");
                let dependency = sdk_root.join("node_modules/@modelcontextprotocol/sdk/dist/esm/server/mcp.js");
                match mutation {
                    "missing" => std::fs::remove_file(&dependency).unwrap(),
                    "tampered" => std::fs::write(&dependency, b"throw Error('damaged dependency');").unwrap(),
                    _ => unreachable!(),
                }
                if restart { clis = ProviderClis::new(data.path()); }
                let release = script(&clis);
                assert!(!needs_release(Some(&previous), &release), "upstream CLI and SDK identities are unchanged");
                let active = clis.root(kind).join("active.json");
                let old_record = std::fs::read(&active).unwrap();
                let old_entries = snapshot(&sdk_root, &token).unwrap();
                let old_digest = tree_digest(&sdk_root, &old_entries, &token).unwrap();
                let releases_before = std::fs::read_dir(clis.root(kind).join("releases")).unwrap().count();
                let native_downloads = clis.releases.requests(&release.tarball);
                let sdk_downloads = clis.releases.requests(&release.sdk.as_ref().unwrap().tarball);
                // Check before execution so the warm SDK cache itself must detect
                // the mutation, rather than relying on an earlier rejection.
                let (_, available) = clis.check(kind, &token).await.unwrap();
                let mut state = ui::OmpUpdate::default();
                record_discovery(&mut state, available, false);
                assert_eq!(state.available_version.as_deref(), Some("1.2.3"), "{mutation}, restart={restart}");
                assert_eq!(state.offer, Some(release.offer(kind)));
                assert!(clis.resolve(noli_gateway::ProviderFamily::Anthropic, &token).await.is_err());
                assert_eq!(clis.releases.requests(&release.tarball), native_downloads);
                assert_eq!(clis.releases.requests(&release.sdk.as_ref().unwrap().tarball), sdk_downloads);
                assert_eq!(std::fs::read_dir(clis.root(kind).join("releases")).unwrap().count(), releases_before);
                assert_eq!(std::fs::read(&active).unwrap(), old_record);
                assert_eq!(snapshot(&sdk_root, &token).unwrap(), old_entries);
                assert_eq!(tree_digest(&sdk_root, &old_entries, &token).unwrap(), old_digest);
                assert_eq!(digest_file(runtime.sdk_module.as_ref().unwrap(), &token).unwrap(), entry_before);

                // The install path must reject a damaged replacement at its
                // shared final verification boundary without selecting it.
                let bad = make_candidate(&clis, &release);
                std::fs::remove_file(bad.staging.path().join("sdk/node_modules/@modelcontextprotocol/sdk/dist/esm/server/mcp.js")).unwrap();
                assert!(verify_candidate(&bad, &token).is_err());
                drop(bad);
                assert_eq!(std::fs::read(&active).unwrap(), old_record);
                assert_eq!(clis.component(kind).selected.lock().as_ref(), Some(&previous));

                // As in the SDK identity repair test, exercise the real staged
                // qualification/publication boundary without an external installer.
                let (release, available) = clis.check(kind, &token).await.unwrap();
                assert!(available.is_some(), "explicit update remains eligible");
                let replacement = make_candidate(&clis, &release);
                version_smoke(&replacement.staging.path().join("package").join(&replacement.selected.executable), kind, "1.2.3", replacement.staging.path(), &token).await.unwrap();
                verify_candidate(&replacement, &token).unwrap();
                std::fs::remove_dir_all(replacement.staging.path().join("smoke-home")).unwrap();
                let installed = publish(&clis.root(kind), replacement, &token).unwrap();
                *clis.component(kind).selected.lock() = Some(installed.clone());
                assert_ne!(installed.release, previous.release);
                assert_eq!(installed.version, previous.version);
                assert_eq!(installed.sdk, previous.sdk, "repair keeps unchanged upstream SDK identity");
                assert_eq!(read_selection(&clis.root(kind), kind, &token).unwrap(), Some(installed));
                clis.resolve(noli_gateway::ProviderFamily::Anthropic, &token).await.unwrap();
                assert_eq!(clis.check(kind, &token).await.unwrap().1, None);
                assert_eq!(snapshot(&sdk_root, &token).unwrap(), old_entries, "old release remains immutable");
                assert_eq!(tree_digest(&sdk_root, &old_entries, &token).unwrap(), old_digest);
                assert_ne!(std::fs::read(&active).unwrap(), old_record);
            }
        }
    }
}
