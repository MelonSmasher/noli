//! Qualifier-owned software inventory, never an operator's active installation.
use std::{collections::BTreeMap, io::Read, path::{Path, PathBuf}};
use sha2::{Digest, Sha256};
use serde_json::{Value, json};

const PACKAGE_NAMES: [&str; 7] = ["pi-coding-agent", "pi-ai", "pi-agent-core", "pi-utils", "pi-catalog", "pi-wire", "pi-natives"];

#[derive(serde::Deserialize, serde::Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ArtifactPins {
    pub version: u8,
    pub omp_version: String,
    pub bridge_version: String,
    /// Declared fixture identity; exact tree digest, not this label, binds bytes.
    pub bridge_commit: String,
    pub bun_version: String,
    pub binary_sha256: String,
    pub bridge_sha256: String,
    pub packages: BTreeMap<String, PackagePin>,
}
#[derive(serde::Deserialize, serde::Serialize)]
#[serde(deny_unknown_fields)]
pub struct PackagePin { pub version: String, pub sha256: String }

pub fn artifact_pins() -> ArtifactPins {
    let path = PathBuf::from(std::env::var_os("NOLI_PARITY_ARTIFACT_PINS").expect("explicit qualifier artifact inventory required"));
    assert!(path.is_absolute());
    let mut bytes = Vec::new();
    std::fs::File::open(&path).unwrap().take(65_537).read_to_end(&mut bytes).unwrap();
    assert!(bytes.len() <= 65_536, "qualifier inventory exceeds its bound");
    let expected = std::env::var("NOLI_PARITY_ARTIFACT_PINS_SHA256").expect("inventory SHA256 required");
    let actual = format!("{:x}", Sha256::digest(&bytes));
    assert_eq!(actual, expected, "qualifier inventory changed");
    let pins: ArtifactPins = serde_json::from_slice(&bytes).unwrap();
    assert_eq!(pins.version, 1);
    assert!(semver::Version::parse(&pins.omp_version).unwrap() >= semver::Version::new(18, 14, 0));
    assert!(semver::Version::parse(&pins.bridge_version).unwrap() >= semver::Version::new(0, 10, 0));
    assert!(pins.bridge_commit.len() == 40 && pins.bridge_commit.bytes().all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte)));
    assert_eq!(pins.packages.len(), PACKAGE_NAMES.len());
    for name in PACKAGE_NAMES { assert!(pins.packages.contains_key(name), "missing package pin: {name}"); }
    for digest in std::iter::once(&pins.binary_sha256).chain(std::iter::once(&pins.bridge_sha256)).chain(pins.packages.values().map(|package| &package.sha256)) {
        assert!(digest.len() == 64 && digest.bytes().all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte)));
    }
    println!("ANTHROPIC_MANAGED_FIXTURE_PINS {}", json!({"manifest":path,"manifest_sha256":actual,"pins":pins}));
    pins
}

impl ArtifactPins {
    pub fn assert_selected(&self, binary: &Path, sdk: &Path, bridge: &Path) {
        assert!(binary.is_absolute() && sdk.is_absolute() && bridge.is_absolute());
        assert_eq!(file_digest(binary), self.binary_sha256, "selected executable differs");
        let package_root = sdk.parent().unwrap();
        for (name, expected) in &self.packages {
            let package = package_root.join(name);
            assert_eq!(tree_digest(&package), expected.sha256, "selected package differs: {name}");
            let manifest: Value = serde_json::from_slice(&std::fs::read(package.join("package.json")).unwrap()).unwrap();
            assert_eq!(manifest["version"], expected.version, "selected package version differs: {name}");
            assert_eq!(manifest["name"], format!("@oh-my-pi/{name}"));
        }
        let sdk_manifest: Value = serde_json::from_slice(&std::fs::read(sdk.join("package.json")).unwrap()).unwrap();
        assert_eq!(sdk_manifest["version"], self.omp_version);
        assert_eq!(tree_digest(bridge), self.bridge_sha256, "selected bridge differs");
        let bridge_manifest: Value = serde_json::from_slice(&std::fs::read(bridge.join("package.json")).unwrap()).unwrap();
        assert_eq!(bridge_manifest["version"], self.bridge_version);
    }
}

pub fn file_digest(path: &Path) -> String {
    let mut file = std::fs::File::open(path).unwrap();
    let mut digest = Sha256::new();
    let mut buffer = [0; 65536];
    loop {
        let count = file.read(&mut buffer).unwrap();
        if count == 0 { break; }
        digest.update(&buffer[..count]);
    }
    format!("{:x}", digest.finalize())
}

/// Sorted relative POSIX path + bytes, both framed by u64 little-endian length.
/// Reject symlinks instead of silently hashing one target and importing another.
pub fn tree_digest(root: &Path) -> String {
    fn collect(root: &Path, directory: &Path, files: &mut Vec<(String, PathBuf)>) {
        for entry in std::fs::read_dir(directory).unwrap() {
            let entry = entry.unwrap();
            let kind = entry.file_type().unwrap();
            assert!(!kind.is_symlink(), "selected package contains a symlink");
            if kind.is_dir() { collect(root, &entry.path(), files); }
            else {
                assert!(kind.is_file());
                files.push((entry.path().strip_prefix(root).unwrap().to_str().unwrap().replace('\\', "/"), entry.path()));
            }
        }
    }
    let mut files = Vec::new();
    collect(root, root, &mut files);
    files.sort_by(|left, right| left.0.cmp(&right.0));
    let mut digest = Sha256::new();
    let mut buffer = [0; 65536];
    for (name, path) in files {
        digest.update((name.len() as u64).to_le_bytes());
        digest.update(name.as_bytes());
        let mut file = std::fs::File::open(path).unwrap();
        digest.update(file.metadata().unwrap().len().to_le_bytes());
        loop {
            let count = file.read(&mut buffer).unwrap();
            if count == 0 { break; }
            digest.update(&buffer[..count]);
        }
    }
    format!("{:x}", digest.finalize())
}
