#![allow(clippy::unwrap_used, clippy::expect_used)]

use super::*;
use minisign::{KeyPair, sign};

const TARGET: Target = Target::LinuxX86_64AppImage;
const DATE: &str = "2026-01-01T00:00:00Z";

fn version(major: u64) -> Version {
    Version::new(major, 0, 0)
}

fn github() -> GithubRelease {
    GithubRelease {
        tag_name: "v2.0.0".into(),
        draft: false,
        prerelease: false,
        html_url: Feed::official().release_url("v2.0.0"),
        published_at: Some(DATE.into()),
        assets: Vec::new(),
    }
}

#[test]
fn release_requires_a_canonical_stable_tag_and_release_page() {
    let feed = Feed::official();
    let current = version(1);
    let mut release = github();
    release.draft = true;
    assert!(matches!(evaluate_release(&feed, &current, &release), Err(DiscoveryError::Draft)));
    release.draft = false;
    release.prerelease = true;
    assert!(matches!(evaluate_release(&feed, &current, &release), Err(DiscoveryError::Prerelease)));
    release.prerelease = false;
    for tag in ["2.0.0", "vv2.0.0", "v02.0.0", "v2.0", "v2.0.0-rc.1", "v2.0.0+ci"] {
        release.tag_name = tag.into();
        release.html_url = feed.release_url(tag);
        assert!(matches!(evaluate_release(&feed, &current, &release), Err(DiscoveryError::InvalidTag)), "{tag}");
    }
    let mut release = github();
    release.html_url = "https://example.test/releases/tag/v2.0.0".into();
    assert!(matches!(evaluate_release(&feed, &current, &release), Err(DiscoveryError::ReleaseUrl)));
}

#[test]
fn release_never_downgrades_and_allows_missing_manifest_as_link_only() {
    let feed = Feed::official();
    let mut release = github();
    // Being most recently published is no indication of version precedence.
    release.published_at = Some("2035-01-01T00:00:00Z".into());
    for current in [version(2), version(3), Version::parse("2.0.0+local").unwrap()] {
        assert!(matches!(evaluate_release(&feed, &current, &release).unwrap(), Release::NotNewer));
    }
    let Release::Newer(newer) = evaluate_release(&feed, &version(1), &release).unwrap() else {
        panic!("expected a link-only release offer");
    };
    assert_eq!(newer.manifest_url, None);
    assert_eq!(newer.release_url, feed.release_url("v2.0.0"));
    assert_eq!(newer.published_at, release.published_at);
}

#[test]
fn qualification_feed_preserves_base_paths_and_requires_manifest_asset_url() {
    let feed = Feed { api_base: "http://127.0.0.1:1234/api/".into(), web_base: "http://127.0.0.1:1234/web".into() };
    assert_eq!(feed.latest_release_url(), "http://127.0.0.1:1234/api/repos/MelonSmasher/noli/releases/latest");
    let mut release = github();
    release.html_url = feed.release_url(&release.tag_name);
    let url = feed.asset_url(&release.tag_name, MANIFEST_ASSET);
    release.assets.push(GithubAsset { name: MANIFEST_ASSET.into(), size: 42, state: "uploaded".into(), browser_download_url: url.clone() });
    let Release::Newer(newer) = evaluate_release(&feed, &version(1), &release).unwrap() else {
        panic!("expected an updater manifest URL");
    };
    assert_eq!(newer.manifest_url, Some(url));
    release.assets[0].size = MAX_MANIFEST_BYTES + 1;
    assert!(matches!(evaluate_release(&feed, &version(1), &release), Err(DiscoveryError::ManifestTooLarge)));
}

fn selection_fixture() -> (Feed, GithubRelease, NewerRelease, Manifest) {
    let feed = Feed::official();
    let mut github = github();
    let name = TARGET.asset_name(&version(2));
    let url = feed.asset_url(&github.tag_name, &name);
    let platform = Platform { name: name.clone(), url: url.clone(), size: 123, signature: STANDARD.encode("signature"), sha256: "a".repeat(64) };
    github.assets.push(GithubAsset { name, size: platform.size, state: "uploaded".into(), browser_download_url: url });
    let Release::Newer(release) = evaluate_release(&feed, &version(1), &github).unwrap() else {
        panic!("expected newer release")
    };
    let manifest = Manifest {
        version: "2.0.0".into(), notes: release.release_url.clone(), pub_date: DATE.into(),
        platforms: BTreeMap::from([(TARGET.key().into(), platform)]),
        noli: Binding { schema: SCHEMA, repository: REPOSITORY.into(), tag: release.tag.clone(), channel: "stable".into() },
    };
    (feed, github, release, manifest)
}

#[test]
fn selection_binds_manifest_and_exact_target() {
    let (feed, github, release, mut manifest) = selection_fixture();
    let select = |manifest| select_payload(&feed, &release, &github, &serde_json::to_vec(&manifest).unwrap(), TARGET);
    let offer = select(manifest.clone()).unwrap();
    assert_eq!(offer.raw_manifest, serde_json::to_value(&manifest).unwrap());
    assert_eq!(offer.offer_id, hex::encode(&Sha256::digest(format!("{}\0{}\0{}\0{}", release.tag, TARGET.key(), offer.platform.sha256, offer.platform.signature))[..16]));
    manifest.noli.tag = "v3.0.0".into();
    assert!(matches!(select(manifest.clone()), Err(DiscoveryError::ManifestBinding)));
    manifest.noli.tag.clone_from(&release.tag);
    manifest.version = "3.0.0".into();
    assert!(matches!(select(manifest.clone()), Err(DiscoveryError::ManifestBinding)));
    manifest.version = release.version.to_string();
    let existing = manifest.platforms.remove(TARGET.key()).unwrap();
    manifest.platforms.insert("linux-x86_64".into(), existing);
    assert!(matches!(select(manifest), Err(DiscoveryError::MissingTarget)));
}

#[test]
fn selection_requires_expected_asset_metadata_and_bounds() {
    let (feed, mut github, release, manifest) = selection_fixture();
    let select = |github: &GithubRelease, manifest| select_payload(&feed, &release, github, &serde_json::to_vec(&manifest).unwrap(), TARGET);
    let mut wrong = manifest.clone();
    wrong.platforms.get_mut(TARGET.key()).unwrap().name = "unrelated.AppImage".into();
    assert!(matches!(select(&github, wrong), Err(DiscoveryError::AssetName)));
    for url in [
        feed.asset_url("latest", &github.assets[0].name),
        format!("https://other.test/MelonSmasher/noli/releases/download/{}/{}", release.tag, github.assets[0].name),
    ] {
        let mut wrong = manifest.clone();
        wrong.platforms.get_mut(TARGET.key()).unwrap().url = url;
        assert!(matches!(select(&github, wrong), Err(DiscoveryError::AssetUrl)));
    }
    github.assets[0].size += 1;
    assert!(matches!(select(&github, manifest.clone()), Err(DiscoveryError::AssetSizeMismatch)));
    github.assets[0].size -= 1;
    github.assets[0].state = "new".into();
    assert!(matches!(select(&github, manifest.clone()), Err(DiscoveryError::AssetNotUploaded)));
    github.assets[0].state = "uploaded".into();
    let mut wrong = manifest.clone();
    wrong.platforms.get_mut(TARGET.key()).unwrap().size = MAX_PAYLOAD_BYTES + 1;
    assert!(matches!(select(&github, wrong), Err(DiscoveryError::PayloadTooLarge)));
    let oversized = vec![b' '; (MAX_MANIFEST_BYTES + 1) as usize];
    assert!(matches!(select_payload(&feed, &release, &github, &oversized, TARGET), Err(DiscoveryError::ManifestTooLarge)));
    for sha256 in ["a".repeat(63), "A".repeat(64), "x".repeat(64)] {
        let mut wrong = manifest.clone();
        wrong.platforms.get_mut(TARGET.key()).unwrap().sha256 = sha256;
        assert!(matches!(select(&github, wrong), Err(DiscoveryError::InvalidDigest)));
    }
    for signature in ["", "?!bad"] {
        let mut wrong = manifest.clone();
        wrong.platforms.get_mut(TARGET.key()).unwrap().signature = signature.into();
        assert!(matches!(select(&github, wrong), Err(DiscoveryError::InvalidSignature)));
    }
}

#[test]
fn manifest_requires_fields_unique_targets_and_known_schema() {
    let (_, _, _, manifest) = selection_fixture();
    let original = serde_json::to_value(manifest).unwrap();
    let mut invalid = original.clone();
    invalid["noli"]["schema"] = serde_json::json!(SCHEMA + 1);
    assert!(serde_json::from_value::<Manifest>(invalid).unwrap_err().to_string().contains("schema"));
    for key in ["version", "notes", "pub_date", "platforms", "noli"] {
        let mut invalid = original.clone();
        invalid.as_object_mut().unwrap().remove(key);
        assert!(serde_json::from_value::<Manifest>(invalid).unwrap_err().to_string().contains("missing field"));
    }
    let serialized = original.to_string().replace("\"platforms\":{", &format!("\"platforms\":{{\"{}\":{},", TARGET.key(), original["platforms"][TARGET.key()]));
    assert!(serde_json::from_str::<Manifest>(&serialized).unwrap_err().to_string().contains("duplicate updater target"));
    let read: GithubRelease = serde_json::from_value(serde_json::json!({
        "tag_name": "v2.0.0", "draft": false, "prerelease": false,
        "html_url": "https://github.com/MelonSmasher/noli/releases/tag/v2.0.0", "unknown": 42
    })).unwrap();
    assert!(read.assets.is_empty());
    assert!(read.published_at.is_none());
}

fn wrap_key(kp: &KeyPair) -> String {
    STANDARD.encode(kp.pk.to_box().unwrap().to_string())
}

fn sign_payload(kp: &KeyPair, bytes: &[u8], filename: &str, version: &Version) -> String {
    let comment = format!("timestamp:1700000000\tfile:{filename}\tversion:{version}");
    STANDARD.encode(sign(None, &kp.sk, bytes, Some(&comment), Some("signature from tauri secret key")).unwrap().to_string())
}

#[test]
fn verified_signature_authenticates_the_offered_version_and_file() {
    let keys = KeyPair::generate_unencrypted_keypair().unwrap();
    let key = wrap_key(&keys);
    let bytes = b"app bytes";
    let (_, _, _, manifest) = selection_fixture();
    let mut platform = manifest.platforms[TARGET.key()].clone();
    platform.size = bytes.len() as u64;
    platform.sha256 = hex::encode(Sha256::digest(bytes));
    platform.signature = sign_payload(&keys, bytes, &platform.name, &version(2));
    verify_payload(bytes, &platform, &version(2), &key).unwrap();

    let other = wrap_key(&KeyPair::generate_unencrypted_keypair().unwrap());
    assert!(matches!(verify_payload(bytes, &platform, &version(2), &other), Err(VerifyError::Signature)));
    assert!(matches!(verify_payload(&bytes[..8], &platform, &version(2), &key), Err(VerifyError::SizeMismatch)));
    let changed = b"APP bytes";
    assert!(matches!(verify_payload(changed, &platform, &version(2), &key), Err(VerifyError::DigestMismatch)));
    let mut rewritten = platform.clone();
    rewritten.sha256 = hex::encode(Sha256::digest(changed));
    assert!(matches!(verify_payload(changed, &rewritten, &version(2), &key), Err(VerifyError::Signature)));

    platform.signature = sign_payload(&keys, bytes, &TARGET.asset_name(&version(1)), &version(1));
    assert!(matches!(verify_payload(bytes, &platform, &version(2), &key), Err(VerifyError::SignedVersion)));
    let other_name = Target::LinuxAarch64AppImage.asset_name(&version(2));
    platform.signature = sign_payload(&keys, bytes, &other_name, &version(2));
    assert!(matches!(verify_payload(bytes, &platform, &version(2), &key), Err(VerifyError::SignedFile)));

    let signed = sign_payload(&keys, bytes, &platform.name, &version(2));
    let edited = String::from_utf8(STANDARD.decode(signed).unwrap()).unwrap().replace("version:2.0.0", "version:1.0.0");
    platform.signature = STANDARD.encode(edited);
    assert!(matches!(verify_payload(bytes, &platform, &version(1), &key), Err(VerifyError::Signature)));
}

#[test]
fn package_checks_magic_architecture_and_minimum_prefix() {
    let mut prefix = [0; 64];
    prefix[..6].copy_from_slice(b"\x7fELF\x02\x01");
    prefix[8..11].copy_from_slice(b"AI\x02");
    prefix[18..20].copy_from_slice(&62u16.to_le_bytes());
    check_package(&prefix, TARGET).unwrap();
    assert!(matches!(check_package(&prefix, Target::LinuxAarch64AppImage), Err(PackageError::Architecture)));
    assert!(matches!(check_package(&prefix[..63], TARGET), Err(PackageError::Truncated)));
    prefix[8] = 0;
    assert!(matches!(check_package(&prefix, TARGET), Err(PackageError::AppImage)));
}

#[test]
fn tauri_config_uses_the_same_production_key() {
    let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../app/src-tauri/tauri.conf.json");
    let config: serde_json::Value = serde_json::from_slice(&std::fs::read(path).expect("read app/src-tauri/tauri.conf.json"))
        .expect("parse app/src-tauri/tauri.conf.json");
    let key = config.pointer("/plugins/updater/pubkey").and_then(serde_json::Value::as_str)
        .expect("app/src-tauri/tauri.conf.json must configure plugins.updater.pubkey");
    assert_eq!(key, PUBLIC_KEY);
    decode_public_key(PUBLIC_KEY).expect("production key is a valid Tauri-wrapped minisign public key");
}

#[test]
fn qualification_build_requires_two_options_and_an_isolated_signer() {
    let directory = tempfile::tempdir().unwrap();
    let root = directory.path();
    let path = root.join(MANIFEST_ASSET);
    let base = ["build", "--assets", root.to_str().unwrap(), "--version", "2.0.0", "--tag", "v2.0.0", "--out", path.to_str().unwrap(), "--published-at", "2026-12-02T00:00:00Z"];
    let run = |extra: &[&str]| crate::cli::run(base.into_iter().chain(extra.iter().copied()).map(str::to_owned));
    let mut feed = Feed::official();
    feed.web_base = "http://127.0.0.1:19000/web".into();
    assert!(run(&["--qualification-target", TARGET.key()]).unwrap_err().contains("together"));
    let scope = ["--qualification-target", TARGET.key(), "--qualification-web", &feed.web_base];
    assert!(run(&scope).unwrap_err().contains("throwaway"));
    let with_key = |key| [scope[0], scope[1], scope[2], scope[3], "--public-key", key];
    assert!(run(&with_key(PUBLIC_KEY)).unwrap_err().contains("production"));

    let keys = KeyPair::generate_unencrypted_keypair().unwrap();
    let key = wrap_key(&keys);
    let version = version(2);
    let name = TARGET.asset_name(&version);
    let mut bytes = [0; 64];
    bytes[..6].copy_from_slice(b"\x7fELF\x02\x01");
    bytes[8..11].copy_from_slice(b"AI\x02");
    bytes[18..20].copy_from_slice(&62u16.to_le_bytes());
    std::fs::write(root.join(&name), bytes).unwrap();
    std::fs::write(root.join(format!("{name}.sig")), sign_payload(&keys, &bytes, &name, &version)).unwrap();
    assert!(run(&with_key(&key)).is_ok());
    let manifest = std::fs::read(path).unwrap();
    let shape: Manifest = serde_json::from_slice(&manifest).unwrap();
    assert_eq!(shape.platforms.keys().collect::<Vec<_>>(), [TARGET.key()]);
    let (_, mut github, mut release, _) = selection_fixture();
    release.release_url = feed.release_url(&release.tag);
    github.html_url = release.release_url.clone();
    let payload = &shape.platforms[TARGET.key()];
    github.assets = vec![GithubAsset { name, size: payload.size, state: "uploaded".into(), browser_download_url: payload.url.clone() }];
    select_payload(&feed, &release, &github, &manifest, TARGET).unwrap();
}
