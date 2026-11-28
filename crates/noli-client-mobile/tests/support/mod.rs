//! A real in-process Noli server reached through Mesh Core descriptors.

#![allow(clippy::unwrap_used, clippy::expect_used, dead_code)]

pub mod core;
pub mod old;

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use noli_adapter_fake::FakeAgent;
use noli_protocol::Agent;
use noli_server::paths::ServerPaths;
use noli_server::runtime::AgentFactory;
use noli_server::{Config, Running};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};

pub const WAIT: Duration = Duration::from_secs(30);

pub struct Server {
    pub dir: tempfile::TempDir,
    pub paths: ServerPaths,
    /// The (fake) agent every thread on this server runs.
    pub agent: Arc<FakeAgent>,
    running: Option<Running>,
}

async fn launch(paths: &ServerPaths, agent: &Arc<FakeAgent>) -> Running {
    let agent = Arc::clone(agent);
    let factory: AgentFactory = Arc::new(move |_| Arc::clone(&agent) as Arc<dyn Agent>);
    noli_server::start(Config {
        paths: paths.clone(),
        secret_store: noli_ui_api::SecretStoreKind::File,
        limits: noli_wire::Limits::DEFAULT,
        agent: Some(factory),
    })
    .await
    .unwrap()
}

impl Server {
    pub async fn start() -> Server {
        let dir = tempfile::tempdir().unwrap();
        let paths = ServerPaths::new(dir.path().join("srv"), dir.path().join("data"));
        managed_selection(&paths.data);
        let agent = Arc::new(FakeAgent::new());
        let running = launch(&paths, &agent).await;
        Server { dir, paths, agent, running: Some(running) }
    }

    /// The paired-application ingress the core bridges granted tunnels to.
    pub fn ingress(&self) -> PathBuf {
        self.paths.dir.join("mesh-ingress.sock")
    }

    pub fn folder(&self, name: &str) -> String {
        self.dir.path().join(name).to_string_lossy().into_owned()
    }

    /// Stops the server, drops every stored command result as the
    /// retention sweep does once they are old (receipts stay), and starts it
    /// again on the same state: the same server id, the same journal.
    pub async fn expire_results(&mut self) {
        if let Some(running) = self.running.take() {
            running.shutdown();
            running.wait().await.unwrap();
        }
        let core = noli_core::Core::open(&self.paths.database()).unwrap();
        assert!(core.expire_receipt_results(i64::MAX).unwrap() > 0, "no result to expire");
        drop(core);
        self.running = Some(launch(&self.paths, &self.agent).await);
    }

    pub async fn stop(mut self) {
        if let Some(running) = self.running.take() {
            running.shutdown();
            running.wait().await.unwrap();
        }
    }
}

/// A managed OMP selection so the server starts its (fake) agent runtime.
fn managed_selection(data: &Path) {
    let asset = match (std::env::consts::OS, std::env::consts::ARCH) {
        ("macos", "aarch64") => "omp-darwin-arm64",
        ("macos", "x86_64") => "omp-darwin-x64",
        ("linux", "aarch64") => "omp-linux-arm64",
        ("linux", "x86_64") => "omp-linux-x64",
        _ => panic!("unsupported managed fixture platform"),
    };
    let bytes = b"#!/bin/sh\nexit 1\n";
    let digest = format!("{:x}", Sha256::digest(bytes));
    let directory = data.join("managed-omp");
    let release = directory.join("releases").join(format!("18.6.1-{asset}-{digest}"));
    std::fs::create_dir_all(&release).unwrap();
    assert!(
        std::process::Command::new("sh")
            .args(["-c", "printf '%s' \"$2\" > \"$1\" && chmod 700 \"$1\"", "sh"])
            .arg(release.join("omp"))
            .arg(std::str::from_utf8(bytes).unwrap())
            .status()
            .unwrap()
            .success()
    );
    std::fs::create_dir_all(directory.join("generations/fake-agent/root")).unwrap();
    std::fs::write(
        directory.join("active.json"),
        serde_json::to_vec(&json!({
            "format": 1, "id": "fake-agent", "binary": { "version": "18.6.1", "asset": asset, "sha256": digest },
            "bridge_version": "0.9.1", "bridge_commit": "a".repeat(40), "state_generation": "fake-agent", "previous": null,
        }))
        .unwrap(),
    )
    .unwrap();
}

pub fn parse(text: &str) -> Value {
    serde_json::from_str(text).unwrap()
}

/// A decimal string the dialect produced, as a number.
pub fn number(value: &Value) -> u64 {
    value.as_str().unwrap_or_else(|| panic!("expected a decimal string, got {value}")).parse().unwrap()
}
