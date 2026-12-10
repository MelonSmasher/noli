#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::fs;
use std::path::Path;
use std::process::{Command, Output};

use base64::{Engine, engine::general_purpose::STANDARD};
use minisign::{KeyPair, sign};
use noli_update_manifest::{Feed, MANIFEST_ASSET, Manifest, Target};
use semver::Version;

fn command(subcommand: &str, directory: &Path, keys: &KeyPair) -> Command {
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_noli-update-manifest"));
    cmd.arg(subcommand)
        .arg("--assets").arg(directory)
        .arg("--public-key").arg(STANDARD.encode(keys.pk.to_box().unwrap().to_string()));
    cmd
}

fn build(directory: &Path, keys: &KeyPair, tag: &str) -> Output {
    command("build", directory, keys)
        .args(["--version", "2.0.0", "--tag", tag, "--published-at", "2026-01-01T00:00:00Z"])
        .arg("--out").arg(directory.join(MANIFEST_ASSET))
        .output().unwrap()
}

fn verify(directory: &Path, keys: &KeyPair) -> Output {
    command("verify", directory, keys)
        .args(["--tag", "v2.0.0"])
        .arg("--manifest").arg(directory.join(MANIFEST_ASSET))
        .output().unwrap()
}

fn stderr(output: &Output) -> &str {
    std::str::from_utf8(&output.stderr).unwrap()
}

fn assert_fails(output: &Output, message: &str) {
    assert!(!output.status.success());
    assert_eq!(stderr(output).lines().count(), 1, "{}", stderr(output));
    assert!(stderr(output).contains(message), "{}", stderr(output));
}

fn fixture(directory: &Path, keys: &KeyPair, target: Target, version: &Version) {
    let name = target.asset_name(version);
    let mut bytes = [0; 128];
    match target {
        Target::LinuxX86_64AppImage | Target::LinuxAarch64AppImage => {
            bytes[..6].copy_from_slice(b"\x7fELF\x02\x01");
            bytes[8..11].copy_from_slice(b"AI\x02");
            bytes[18] = if target == Target::LinuxX86_64AppImage { 62 } else { 183 };
        }
        Target::DarwinAarch64App | Target::DarwinX86_64App => {
            bytes[..2].copy_from_slice(b"\x1f\x8b");
        }
        Target::WindowsX86_64Nsis => bytes[..2].copy_from_slice(b"MZ"),
    }
    let comment = format!("timestamp:1700000000\tfile:{name}\tversion:{version}");
    let signature = sign(None, &keys.sk, bytes.as_slice(), Some(&comment), Some("signature from tauri secret key")).unwrap();
    fs::write(directory.join(&name), bytes).unwrap();
    fs::write(directory.join(format!("{name}.sig")), STANDARD.encode(signature.to_string())).unwrap();
}

#[test]
fn build_projects_every_target_and_verify_detects_tampering() {
    let directory = tempfile::tempdir().unwrap();
    let dir = directory.path();
    let keys = KeyPair::generate_unencrypted_keypair().unwrap();
    let version = Version::new(2, 0, 0);
    for target in Target::ALL {
        fixture(dir, &keys, target, &version);
    }
    let output = build(dir, &keys, "v2.0.0");
    assert!(output.status.success(), "{}", stderr(&output));
    let path = dir.join(MANIFEST_ASSET);
    let json = fs::read_to_string(&path).unwrap();
    let manifest: Manifest = serde_json::from_str(&json).unwrap();
    assert_eq!(manifest.notes, Feed::official().release_url("v2.0.0"));
    assert_eq!(manifest.platforms.keys().map(String::as_str).collect::<Vec<_>>(),
        ["darwin-aarch64-app", "darwin-x86_64-app", "linux-aarch64-appimage", "linux-x86_64-appimage", "windows-x86_64-nsis"]);
    assert_eq!(json, format!("{}\n", serde_json::to_string_pretty(&manifest).unwrap()));
    assert!(json.starts_with("{\n  \"version\": \"2.0.0\",\n  \"notes\": "));

    let output = verify(dir, &keys);
    assert!(output.status.success(), "{}", stderr(&output));
    let path = dir.join(Target::WindowsX86_64Nsis.asset_name(&version));
    let mut uploaded = fs::read(&path).unwrap();
    uploaded[127] ^= 1;
    fs::write(&path, uploaded).unwrap();
    assert_fails(&verify(dir, &keys), "checksum does not match");
}

#[test]
fn build_refuses_incomplete_invalid_or_extra_version_assets() {
    let directory = tempfile::tempdir().unwrap();
    let dir = directory.path();
    let keys = KeyPair::generate_unencrypted_keypair().unwrap();
    let version = Version::new(2, 0, 0);
    let linux = Target::LinuxX86_64AppImage;
    let mac = Target::DarwinX86_64App;
    fixture(dir, &keys, Target::LinuxAarch64AppImage, &version);
    assert_fails(&build(dir, &keys, "v2.0.0"), "missing updater payload");
    fixture(dir, &keys, linux, &version);
    let linux_sig = format!("{}.sig", linux.asset_name(&version));
    fs::remove_file(dir.join(&linux_sig)).unwrap();
    assert_fails(&build(dir, &keys, "v2.0.0"), &linux_sig);
    fixture(dir, &keys, linux, &version);
    fixture(dir, &keys, Target::DarwinAarch64App, &version);
    fixture(dir, &keys, Target::WindowsX86_64Nsis, &version);
    fixture(dir, &keys, mac, &version);
    let mac_sig = format!("{}.sig", mac.asset_name(&version));
    fs::write(dir.join(&mac_sig), "not base64").unwrap();
    assert_fails(&build(dir, &keys, "v2.0.0"), &mac_sig);
    fixture(dir, &keys, mac, &version);
    fixture(dir, &keys, linux, &Version::new(1, 0, 0));
    assert_fails(&build(dir, &keys, "v2.0.0"), "does not match --version");
    assert_fails(&build(dir, &keys, "v2.0.1"), "--tag must be exactly v followed by --version");
    assert!(!dir.join(MANIFEST_ASSET).exists());
}
