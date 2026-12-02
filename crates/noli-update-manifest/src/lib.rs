//! Metadata validation and payload verification shared by release CI and the desktop updater.

use std::cmp::Ordering;
use std::collections::BTreeMap;

use base64::{Engine, engine::general_purpose::STANDARD};
use minisign_verify::{PublicKey, Signature};
use semver::Version;
use serde::{Deserialize, Deserializer, Serialize, de};
use sha2::{Digest, Sha256};
use thiserror::Error;
use time::{OffsetDateTime, format_description::well_known::Rfc3339};

// The bin dispatches here so its streaming file verification uses the same validators.
#[doc(hidden)]
pub mod cli;

pub const REPOSITORY: &str = "MelonSmasher/noli";
pub const MANIFEST_ASSET: &str = "noli-updater.json";
pub const SCHEMA: u32 = 1;
pub const MAX_RELEASE_JSON_BYTES: u64 = 4 * 1024 * 1024;
pub const MAX_MANIFEST_BYTES: u64 = 256 * 1024;
pub const MAX_PAYLOAD_BYTES: u64 = 1024 * 1024 * 1024;
/// Production minisign public key in Tauri's base64 wrapping.
pub const PUBLIC_KEY: &str = "dW50cnVzdGVkIGNvbW1lbnQ6IG1pbmlzaWduIHB1YmxpYyBrZXk6IDQ0QTJCMkJDNjc3NTU1QjIKUldTeVZYVm52TEtpUk84YXlhQUpYZ2dkYXQ3WlJKUmtlTVR1MnhZTG9JNld2bmtodldwSGd1REwK";

#[derive(Clone, Debug)]
pub struct Feed {
    pub api_base: String,
    pub web_base: String,
}

impl Feed {
    pub fn official() -> Feed {
        Self {
            api_base: "https://api.github.com".into(),
            web_base: "https://github.com".into(),
        }
    }

    pub fn latest_release_url(&self) -> String {
        format!("{}/repos/{REPOSITORY}/releases/latest", self.api_base.trim_end_matches('/'))
    }

    pub fn release_url(&self, tag: &str) -> String {
        format!("{}/{REPOSITORY}/releases/tag/{tag}", self.web_base.trim_end_matches('/'))
    }

    pub fn asset_url(&self, tag: &str, name: &str) -> String {
        format!("{}/{REPOSITORY}/releases/download/{tag}/{name}", self.web_base.trim_end_matches('/'))
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
pub enum Target {
    LinuxX86_64AppImage,
    LinuxAarch64AppImage,
    DarwinAarch64App,
    DarwinX86_64App,
    WindowsX86_64Nsis,
}

impl Target {
    pub const ALL: [Target; 5] = [
        Self::LinuxX86_64AppImage,
        Self::LinuxAarch64AppImage,
        Self::DarwinAarch64App,
        Self::DarwinX86_64App,
        Self::WindowsX86_64Nsis,
    ];

    pub fn key(self) -> &'static str {
        match self {
            Self::LinuxX86_64AppImage => "linux-x86_64-appimage",
            Self::LinuxAarch64AppImage => "linux-aarch64-appimage",
            Self::DarwinAarch64App => "darwin-aarch64-app",
            Self::DarwinX86_64App => "darwin-x86_64-app",
            Self::WindowsX86_64Nsis => "windows-x86_64-nsis",
        }
    }

    pub fn from_key(key: &str) -> Option<Target> {
        Self::ALL.into_iter().find(|target| target.key() == key)
    }

    pub fn asset_name(self, version: &Version) -> String {
        format!("Noli_{version}{}", self.asset_suffix())
    }

    fn asset_suffix(self) -> &'static str {
        match self {
            Self::LinuxX86_64AppImage => "_amd64.AppImage",
            Self::LinuxAarch64AppImage => "_aarch64.AppImage",
            Self::DarwinAarch64App => "_aarch64.app.tar.gz",
            Self::DarwinX86_64App => "_x86_64.app.tar.gz",
            Self::WindowsX86_64Nsis => "_x64-setup.exe",
        }
    }

    /// macOS and Windows remain link-only until their real-package update paths are qualified.
    pub fn self_install_enabled(self) -> bool {
        matches!(self, Self::LinuxX86_64AppImage | Self::LinuxAarch64AppImage)
    }

    pub fn current(installer: &str) -> Option<Target> {
        match (std::env::consts::OS, std::env::consts::ARCH, installer) {
            ("linux", "x86_64", "appimage") => Some(Self::LinuxX86_64AppImage),
            ("linux", "aarch64", "appimage") => Some(Self::LinuxAarch64AppImage),
            ("macos", "aarch64", "app") => Some(Self::DarwinAarch64App),
            ("macos", "x86_64", "app") => Some(Self::DarwinX86_64App),
            ("windows", "x86_64", "nsis") => Some(Self::WindowsX86_64Nsis),
            _ => None,
        }
    }
}

/// Tauri static update manifest plus the metadata binding for Noli's stable release channel.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
pub struct Manifest {
    pub version: String,
    pub notes: String,
    pub pub_date: String,
    #[serde(deserialize_with = "unique_platforms")]
    pub platforms: BTreeMap<String, Platform>,
    pub noli: Binding,
}

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
pub struct Platform {
    pub url: String,
    pub signature: String,
    pub name: String,
    pub size: u64,
    pub sha256: String,
}

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
pub struct Binding {
    #[serde(deserialize_with = "known_schema")]
    pub schema: u32,
    pub repository: String,
    pub tag: String,
    pub channel: String,
}

fn known_schema<'de, D: Deserializer<'de>>(deserializer: D) -> Result<u32, D::Error> {
    let schema = u32::deserialize(deserializer)?;
    if schema != SCHEMA {
        return Err(de::Error::custom("unsupported Noli update manifest schema"));
    }
    Ok(schema)
}

fn unique_platforms<'de, D: Deserializer<'de>>(deserializer: D) -> Result<BTreeMap<String, Platform>, D::Error> {
    struct UniquePlatforms;

    impl<'de> de::Visitor<'de> for UniquePlatforms {
        type Value = BTreeMap<String, Platform>;

        fn expecting(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
            formatter.write_str("a map of unique updater targets")
        }

        fn visit_map<M: de::MapAccess<'de>>(self, mut map: M) -> Result<Self::Value, M::Error> {
            let mut platforms = BTreeMap::new();
            while let Some((key, platform)) = map.next_entry()? {
                if platforms.insert(key, platform).is_some() {
                    return Err(de::Error::custom("duplicate updater target"));
                }
            }
            Ok(platforms)
        }
    }

    deserializer.deserialize_map(UniquePlatforms)
}

/// Subset of GitHub's release JSON. Unknown fields are ignored.
#[derive(Deserialize, Clone, Debug)]
pub struct GithubRelease {
    pub tag_name: String,
    pub draft: bool,
    pub prerelease: bool,
    pub html_url: String,
    #[serde(default)]
    pub published_at: Option<String>,
    #[serde(default)]
    pub assets: Vec<GithubAsset>,
}

#[derive(Deserialize, Clone, Debug)]
pub struct GithubAsset {
    pub name: String,
    pub size: u64,
    #[serde(default)]
    pub state: String,
    pub browser_download_url: String,
}

#[derive(Clone, Debug)]
pub enum Release {
    NotNewer,
    Newer(NewerRelease),
}

#[derive(Clone, Debug)]
pub struct NewerRelease {
    pub version: Version,
    pub tag: String,
    pub release_url: String,
    pub published_at: Option<String>,
    /// None when the manifest is absent and the release can only be opened as a link.
    pub manifest_url: Option<String>,
}

#[derive(Debug, Error)]
pub enum DiscoveryError {
    #[error("The latest Noli release is a draft; wait until it is published.")]
    Draft,
    #[error("The latest Noli release is a prerelease, not a stable update.")]
    Prerelease,
    #[error("The Noli release tag must be v followed by a stable version such as v1.2.3.")]
    InvalidTag,
    #[error("The Noli release page is not at the expected repository and tag URL.")]
    ReleaseUrl,
    #[error("The Noli updater manifest exceeds the download limit.")]
    ManifestTooLarge,
    #[error("The Noli updater manifest is invalid: {0}")]
    ManifestJson(#[source] serde_json::Error),
    #[error("The Noli updater manifest does not match the stable release tag and version.")]
    ManifestBinding,
    #[error("The Noli updater manifest publication date is not RFC3339.")]
    PublicationDate,
    #[error("This release has no exact updater payload for this install target.")]
    MissingTarget,
    #[error("The Noli updater payload filename does not match its release version and target.")]
    AssetName,
    #[error("The Noli updater asset is not at the expected tag-scoped URL.")]
    AssetUrl,
    #[error("The Noli updater payload is missing from the release assets.")]
    MissingAsset,
    #[error("The Noli release contains duplicate updater assets.")]
    DuplicateAsset,
    #[error("The Noli updater asset has not been uploaded yet.")]
    AssetNotUploaded,
    #[error("The Noli updater payload size does not match the GitHub release asset.")]
    AssetSizeMismatch,
    #[error("The Noli updater payload exceeds the download limit.")]
    PayloadTooLarge,
    #[error("The Noli updater payload checksum must be 64 lowercase hexadecimal characters.")]
    InvalidDigest,
    #[error("The Noli updater payload signature is not valid base64.")]
    InvalidSignature,
}

fn stable_version(value: &str) -> Option<Version> {
    Version::parse(value).ok().filter(|v| v.pre.is_empty() && v.build.is_empty())
}

fn tag_version(tag: &str) -> Result<Version, DiscoveryError> {
    stable_version(tag.strip_prefix('v').ok_or(DiscoveryError::InvalidTag)?)
        .ok_or(DiscoveryError::InvalidTag)
}

fn release_asset<'a>(release: &'a GithubRelease, name: &str) -> Result<Option<&'a GithubAsset>, DiscoveryError> {
    let mut matching = release.assets.iter().filter(|asset| asset.name == name);
    let asset = matching.next();
    if matching.next().is_some() {
        return Err(DiscoveryError::DuplicateAsset);
    }
    Ok(asset)
}

fn check_release_asset(asset: &GithubAsset, expected_url: &str) -> Result<(), DiscoveryError> {
    if asset.state != "uploaded" {
        return Err(DiscoveryError::AssetNotUploaded);
    }
    if asset.browser_download_url != expected_url {
        return Err(DiscoveryError::AssetUrl);
    }
    Ok(())
}

pub fn evaluate_release(feed: &Feed, current: &Version, release: &GithubRelease) -> Result<Release, DiscoveryError> {
    if release.draft {
        return Err(DiscoveryError::Draft);
    }
    if release.prerelease {
        return Err(DiscoveryError::Prerelease);
    }
    let version = tag_version(&release.tag_name)?;
    let release_url = feed.release_url(&release.tag_name);
    if release.html_url != release_url {
        return Err(DiscoveryError::ReleaseUrl);
    }
    if version.cmp_precedence(current) != Ordering::Greater {
        return Ok(Release::NotNewer);
    }

    let manifest_url = if let Some(asset) = release_asset(release, MANIFEST_ASSET)? {
        let url = feed.asset_url(&release.tag_name, MANIFEST_ASSET);
        check_release_asset(asset, &url)?;
        if asset.size > MAX_MANIFEST_BYTES {
            return Err(DiscoveryError::ManifestTooLarge);
        }
        Some(url)
    } else {
        None
    };
    Ok(Release::Newer(NewerRelease {
        version,
        tag: release.tag_name.clone(),
        release_url,
        published_at: release.published_at.clone(),
        manifest_url,
    }))
}

#[derive(Clone, Debug)]
pub struct VerifiedOffer {
    pub target: Target,
    pub platform: Platform,
    /// Manifest JSON for tauri-plugin-updater's `Updater::restore_update`.
    pub raw_manifest: serde_json::Value,
    /// First 16 bytes of SHA-256 over the tag, target key, digest and signature, separated by NULs.
    pub offer_id: String,
}

fn parse_manifest(bytes: &[u8], tag: &str, version: &Version) -> Result<Manifest, DiscoveryError> {
    if bytes.len() as u64 > MAX_MANIFEST_BYTES {
        return Err(DiscoveryError::ManifestTooLarge);
    }
    let manifest: Manifest = serde_json::from_slice(bytes).map_err(DiscoveryError::ManifestJson)?;
    if manifest.noli.repository != REPOSITORY
        || manifest.noli.tag != tag
        || manifest.noli.channel != "stable"
        || stable_version(&manifest.version).as_ref() != Some(version)
    {
        return Err(DiscoveryError::ManifestBinding);
    }
    if !valid_publication_date(&manifest.pub_date) {
        return Err(DiscoveryError::PublicationDate);
    }
    Ok(manifest)
}

fn valid_publication_date(value: &str) -> bool {
    OffsetDateTime::parse(value, &Rfc3339).is_ok()
}

fn check_platform(feed: &Feed, tag: &str, version: &Version, target: Target, platform: &Platform) -> Result<(), DiscoveryError> {
    if platform.name != target.asset_name(version) {
        return Err(DiscoveryError::AssetName);
    }
    if platform.url != feed.asset_url(tag, &platform.name) {
        return Err(DiscoveryError::AssetUrl);
    }
    if platform.size > MAX_PAYLOAD_BYTES {
        return Err(DiscoveryError::PayloadTooLarge);
    }
    if platform.sha256.len() != 64 || !platform.sha256.bytes().all(|byte| matches!(byte, b'0'..=b'9' | b'a'..=b'f')) {
        return Err(DiscoveryError::InvalidDigest);
    }
    if platform.signature.is_empty() || STANDARD.decode(&platform.signature).is_err() {
        return Err(DiscoveryError::InvalidSignature);
    }
    Ok(())
}

pub fn select_payload(feed: &Feed, release: &NewerRelease, github: &GithubRelease, manifest: &[u8], target: Target) -> Result<VerifiedOffer, DiscoveryError> {
    if release.tag != github.tag_name || tag_version(&release.tag)? != release.version {
        return Err(DiscoveryError::ManifestBinding);
    }
    let mut manifest = parse_manifest(manifest, &release.tag, &release.version)?;
    let platform = manifest.platforms.remove(target.key()).ok_or(DiscoveryError::MissingTarget)?;
    check_platform(feed, &release.tag, &release.version, target, &platform)?;
    let asset = release_asset(github, &platform.name)?.ok_or(DiscoveryError::MissingAsset)?;
    check_release_asset(asset, &platform.url)?;
    if asset.size != platform.size {
        return Err(DiscoveryError::AssetSizeMismatch);
    }

    let mut sha = Sha256::new();
    for field in [&release.tag, target.key(), &platform.sha256] {
        sha.update(field.as_bytes());
        sha.update([0]);
    }
    sha.update(platform.signature.as_bytes());
    let offer_id = hex::encode(&sha.finalize()[..16]);

    // Rebuild from the validated schema rather than passing unchecked fields or fallback entries
    // to Tauri. Bind its installer to the exact same entry selected here.
    manifest.platforms.clear();
    let mut raw_manifest = serde_json::to_value(manifest).map_err(DiscoveryError::ManifestJson)?;
    raw_manifest["platforms"][target.key()] = serde_json::to_value(&platform).map_err(DiscoveryError::ManifestJson)?;
    Ok(VerifiedOffer { target, platform, raw_manifest, offer_id })
}

#[derive(Debug, Error)]
pub enum VerifyError {
    #[error("The download size does not match the release manifest. Download the update again.")]
    SizeMismatch,
    #[error("The download checksum does not match the release manifest. Download the update again.")]
    DigestMismatch,
    #[error("The configured Noli updater public key is invalid.")]
    PublicKey,
    #[error("The Noli updater signature could not be decoded. Get the update from the official release page.")]
    SignatureEncoding,
    #[error("The Noli updater signature did not verify with the configured key. Get the update from the official release page.")]
    Signature,
    #[error("The version in the signed payload does not match the offered version.")]
    SignedVersion,
    #[error("The filename in the signed payload does not match the offered asset.")]
    SignedFile,
}

fn decode_public_key(wrapped: &str) -> Result<PublicKey, VerifyError> {
    let decoded = STANDARD.decode(wrapped).map_err(|_| VerifyError::PublicKey)?;
    let text = std::str::from_utf8(&decoded).map_err(|_| VerifyError::PublicKey)?;
    PublicKey::decode(text).map_err(|_| VerifyError::PublicKey)
}

fn decode_signature(wrapped: &str) -> Result<Signature, VerifyError> {
    let decoded = STANDARD.decode(wrapped).map_err(|_| VerifyError::SignatureEncoding)?;
    let text = std::str::from_utf8(&decoded).map_err(|_| VerifyError::SignatureEncoding)?;
    Signature::decode(text).map_err(|_| VerifyError::SignatureEncoding)
}

// Call only after minisign verifies the global signature that authenticates this comment.
fn check_signed_binding(signature: &Signature, name: &str, version: &Version) -> Result<(), VerifyError> {
    let trusted = signature.trusted_comment();
    let mut versions = trusted.split('\t').filter_map(|field| field.strip_prefix("version:"));
    let signed_version = versions.next().and_then(|value| Version::parse(value.strip_prefix('v').unwrap_or(value)).ok());
    if signed_version.as_ref() != Some(version) || versions.next().is_some() {
        return Err(VerifyError::SignedVersion);
    }
    let mut files = trusted.split('\t').filter_map(|field| field.strip_prefix("file:"));
    if files.next() != Some(name) || files.next().is_some() {
        return Err(VerifyError::SignedFile);
    }
    Ok(())
}

pub fn verify_payload(bytes: &[u8], platform: &Platform, version: &Version, public_key: &str) -> Result<(), VerifyError> {
    if bytes.len() as u64 != platform.size || platform.size > MAX_PAYLOAD_BYTES {
        return Err(VerifyError::SizeMismatch);
    }
    if hex::encode(Sha256::digest(bytes)) != platform.sha256 {
        return Err(VerifyError::DigestMismatch);
    }
    let key = decode_public_key(public_key)?;
    let signature = decode_signature(&platform.signature)?;
    key.verify(bytes, &signature, true).map_err(|_| VerifyError::Signature)?;
    check_signed_binding(&signature, &platform.name, version)
}

#[derive(Clone, Copy, Debug, Error)]
pub enum PackageError {
    #[error("The updater payload header is truncated; download the complete file.")]
    Truncated,
    #[error("The updater payload is not a 64-bit little-endian AppImage (type 2).")]
    AppImage,
    #[error("The AppImage architecture does not match this update target.")]
    Architecture,
    #[error("The macOS updater package is not a gzip archive.")]
    Gzip,
    #[error("The Windows updater package is not an MZ executable.")]
    WindowsExe,
}

pub fn check_package(prefix: &[u8], target: Target) -> Result<(), PackageError> {
    if prefix.len() < 64 {
        return Err(PackageError::Truncated);
    }
    match target {
        Target::LinuxX86_64AppImage | Target::LinuxAarch64AppImage => {
            if !prefix.starts_with(b"\x7fELF\x02\x01") || &prefix[8..11] != b"AI\x02" {
                return Err(PackageError::AppImage);
            }
            let expected = if target == Target::LinuxX86_64AppImage { 62 } else { 183 };
            if u16::from_le_bytes([prefix[18], prefix[19]]) != expected {
                return Err(PackageError::Architecture);
            }
        }
        Target::DarwinAarch64App | Target::DarwinX86_64App => {
            if !prefix.starts_with(b"\x1f\x8b") {
                return Err(PackageError::Gzip);
            }
        }
        Target::WindowsX86_64Nsis => {
            if !prefix.starts_with(b"MZ") {
                return Err(PackageError::WindowsExe);
            }
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests;
