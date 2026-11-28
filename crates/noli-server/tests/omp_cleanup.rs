//! Exercises the shipped CLI rather than a test-only cleanup wrapper.
#![allow(clippy::unwrap_used, clippy::expect_used)]
use std::path::Path;
use std::process::Command;
use noli_core::{CommandId, Core, DecidedEvent, ThreadId};
use noli_server::{instance::InstanceLock, paths::{ServerPaths, create_private_dir, write_atomic}};
use noli_ui_api as ui;
use sha2::{Digest, Sha256};
use serde_json::{Value, json};

fn seed(path: &Path) -> ServerPaths {
    let paths = ServerPaths::new(path.into(), path.into()); paths.create().unwrap();
    let core = Core::open(&paths.database()).unwrap();
    let mut settings = core.settings().unwrap().0;
    for id in ["unused", "historical"] { settings.omp.profiles.push(ui::OmpProfile { id: id.into(), ..settings.omp.profiles[0].clone() }); }
    core.apply(None, &CommandId::generate(), vec![DecidedEvent::SettingsChanged { settings }], Vec::new()).unwrap();
    let managed = path.join("managed-omp");
    let root = managed.join("generations/cli-fixture/root"); create_private_dir(&root).unwrap();
    let bytes = b"#!/bin/sh\nexit 1\n";
    let sha256 = format!("{:x}", Sha256::digest(bytes));
    let os = if cfg!(target_os = "macos") { "darwin" } else { "linux" };
    let arch = if cfg!(target_arch = "aarch64") { "arm64" } else { "x64" };
    let libc = if cfg!(target_env = "musl") { "-musl" } else { "" };
    let asset = format!("omp-{os}{libc}-{arch}");
    let binary = managed.join(format!("releases/18.6.1-{asset}-{sha256}/omp"));
    create_private_dir(binary.parent().unwrap()).unwrap();
    assert!(Command::new("sh")
        .args(["-c", "printf '%s' \"$2\" > \"$1\" && chmod 700 \"$1\"", "sh"])
        .arg(&binary).arg(std::str::from_utf8(bytes).unwrap())
        .status().unwrap().success());
    write_atomic(&managed.join("active.json"), &serde_json::to_vec(&json!({"format":1,"id":"cli-fixture","state_generation":"cli-fixture","binary":{"version":"18.6.1","asset":asset,"sha256":sha256},"bridge_version":"0.9.1","bridge_commit":"a".repeat(40),"previous":null})).unwrap(), 0o600).unwrap();
    for id in ["default", "unused", "historical"] {
        let hash = format!("{:x}", Sha256::digest(id.as_bytes()));
        let agent = root.join(format!("profiles/noli-{}/agent", &hash[..48])); create_private_dir(&agent).unwrap();
        write_atomic(&agent.join("config.yml"), b"fixture: recoverable\n", 0o600).unwrap();
        if id == "historical" {
            let thread = ThreadId::new("archived-native");
            let session = agent.join("sessions/original.jsonl"); create_private_dir(session.parent().unwrap()).unwrap();
            write_atomic(&session, b"{\"id\":\"original\"}\n", 0o600).unwrap();
            core.decide(&thread, &[
                DecidedEvent::ThreadCreated { project_id: None, title: "Archived".into(), workspace: ui::Workspace { kind: ui::WorkspaceKind::Temporary, path: path.to_string_lossy().into(), branch: None, base: None }, settings: ui::ThreadSettings { prewalk: None, auto_compaction: None, extended_context: None, approval: ui::ApprovalMode::AgentDefault, model: None, thinking: None, profile: Some(id.into()) } },
                DecidedEvent::BindingActivated { binding_id: noli_core::BindingId::new("original-binding"), session: noli_protocol::NativeSessionId::new("original"), handle: noli_protocol::ResumeHandle(json!({"sessionId":"original","sessionFile":session})), parent: None, branched_from: None },
                DecidedEvent::ThreadArchived,
            ]).unwrap();
        }
    }
    paths
}
fn cli(paths: &ServerPaths, apply: bool) -> std::process::Output {
    let mut command = Command::new(env!("CARGO_BIN_EXE_noli-server"));
    command.env("NOLI_SERVER_DIR", &paths.dir).env("NOLI_DATA_DIR", &paths.data).arg("omp-cleanup");
    if apply { command.arg("--apply"); }
    command.output().unwrap()
}
#[test]
fn single_environment_cleanup_binary_preview_apply_idempotence_busy_and_archived_preservation() {
    let dir = tempfile::tempdir().unwrap(); let paths = seed(dir.path());
    let core = Core::open(&paths.database()).unwrap();
    let before = core.profile_native_bindings("historical").unwrap(); drop(core);
    let preview = cli(&paths, false); assert!(preview.status.success(), "{}", String::from_utf8_lossy(&preview.stderr));
    let report: Value = serde_json::from_slice(&preview.stdout).unwrap();
    assert_eq!(report["apply"], false); assert_eq!(report["removable"], json!(["unused"])); assert!(report["retained"]["historical"].is_array());
    let lock = InstanceLock::acquire(&paths).unwrap(); assert!(!cli(&paths, true).status.success());
    let alias = ServerPaths::new(dir.path().join("different-server"), paths.data.clone()); alias.create().unwrap();
    assert!(!cli(&alias, true).status.success()); drop(lock);
    let applied = cli(&paths, true); assert!(applied.status.success(), "{}", String::from_utf8_lossy(&applied.stderr));
    let report: Value = serde_json::from_slice(&applied.stdout).unwrap(); assert!(report["quarantine"].is_string());
    let again = cli(&paths, true); assert!(again.status.success());
    assert_eq!(serde_json::from_slice::<Value>(&again.stdout).unwrap()["removable"], json!([]));
    let core = Core::open(&paths.database()).unwrap(); core.rebuild_projections().unwrap();
    assert_eq!(core.profile_native_bindings("historical").unwrap(), before);
    assert!(core.settings().unwrap().0.omp.profile(Some("unused")).is_none());
    assert!(Path::new(before[0].3["sessionFile"].as_str().unwrap()).is_file());
}
