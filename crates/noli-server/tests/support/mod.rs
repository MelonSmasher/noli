//! Fake-agent tests still exercise the managed-selection boundary.
use std::path::Path;
use sha2::{Digest, Sha256};
use serde_json::json;

pub fn managed_selection(data: &Path) {
    let (asset, executable) = match (std::env::consts::OS, std::env::consts::ARCH) {
        ("macos", "aarch64") => ("omp-darwin-arm64", "omp"),
        ("macos", "x86_64") => ("omp-darwin-x64", "omp"),
        ("linux", "aarch64") => ("omp-linux-arm64", "omp"),
        ("linux", "x86_64") => ("omp-linux-x64", "omp"),
        ("windows", "aarch64") => ("omp-windows-arm64.exe", "omp.exe"),
        ("windows", "x86_64") => ("omp-windows-x64.exe", "omp.exe"),
        _ => panic!("unsupported managed fixture platform"),
    };
    let bytes = b"#!/bin/sh\nexit 1\n";
    let digest = format!("{:x}", Sha256::digest(bytes));
    let directory = data.join("managed-omp");
    let release = directory.join("releases").join(format!("18.6.1-{asset}-{digest}"));
    std::fs::create_dir_all(&release).unwrap();
    // A child owns the write handle, so concurrent forks cannot inherit it.
    #[cfg(unix)]
    assert!(std::process::Command::new("sh")
        .args(["-c", "printf '%s' \"$2\" > \"$1\" && chmod 700 \"$1\"", "sh"])
        .arg(release.join(executable)).arg(std::str::from_utf8(bytes).unwrap())
        .status().unwrap().success());
    // Windows children inherit only handles marked inheritable, which std's
    // files never are, and nothing runs this stand-in.
    #[cfg(windows)]
    std::fs::write(release.join(executable), bytes).unwrap();
    std::fs::create_dir_all(directory.join("generations/fake-agent/root")).unwrap();
    std::fs::write(directory.join("active.json"), serde_json::to_vec(&json!({
        "format": 1, "id": "fake-agent", "binary": { "version": "18.6.1", "asset": asset, "sha256": digest },
        "bridge_version": "0.1.0", "bridge_commit": "a".repeat(40), "state_generation": "fake-agent", "previous": null,
    })).unwrap()).unwrap();
}
