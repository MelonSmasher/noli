//! Private file boundary tests; native-schema smoke is opt-in against the installed official SDK.
#![allow(clippy::expect_used, clippy::unwrap_used, clippy::panic, dead_code)]

#[path = "../src/native_resources.rs"]
mod native_resources;
#[path = "../src/native_workflows.rs"]
mod native_workflows;
#[path = "../src/skill_install.rs"]
mod skill_install;
#[path = "../src/bundled_skills.rs"]
mod bundled_skills;

use noli_server::paths;

use noli_server::{native_schema, native_settings};

use std::collections::BTreeMap;
use std::path::PathBuf;
use std::sync::Arc;
use native_resources::{NativeResourceRoots, NativeResourceStore, NativeResourceValidator, NativeValidation, MAX_RESOURCE_BYTES};
use noli_adapter_omp::{LaunchCommand, Launcher, LocalLauncher};
use noli_protocol::AgentError;
use noli_ui_api::NativeResourceKind as Kind;
use native_workflows::{NativeSdk, NativeWorkflows};

#[derive(Debug)]
struct BoundaryValidator;
#[async_trait::async_trait]
impl NativeResourceValidator for BoundaryValidator {
    async fn validate(&self, _: &Kind, _: &str, content: &str) -> Result<NativeValidation, String> {
        Ok(NativeValidation {
            diagnostics: if content == "invalid" { vec!["Rejected by validator".into()] } else { Vec::new() },
            protected: content.contains("protected test fixture"),
            executable: content.contains("executable test fixture"),
            name: None,
        })
    }
}
fn store() -> (tempfile::TempDir, NativeResourceStore) {
    let temp = tempfile::tempdir().unwrap();
    let roots = NativeResourceRoots { agent: temp.path().join("agent"), config: temp.path().join("config"), data: temp.path().join("data") };
    for root in [&roots.agent, &roots.config, &roots.data] { std::fs::create_dir(root).unwrap(); }
    let store = NativeResourceStore::new(roots, Arc::new(BoundaryValidator)).unwrap();
    (temp, store)
}

#[tokio::test]
async fn atomic_revision_preserves_unrelated_resources_and_rejects_stale_deletion() {
    let (_temp, store) = store();
    let first = store.write(Kind::Agents, "agent/agents/reviewer.md", "first", None, false).await.unwrap();
    let sibling = store.write(Kind::Agents, "agent/agents/other.md", "unrelated", None, false).await.unwrap();
    assert!(store.write(Kind::Agents, &first.path, "overwrite", None, false).await.is_err());
    let second = store.write(Kind::Agents, &first.path, "second", Some(&first.revision), false).await.unwrap();
    assert_ne!(first.revision, second.revision);
    assert!(store.write(Kind::Agents, &first.path, "third", Some(&first.revision), false).await.is_err());
    assert_eq!(store.read(Kind::Agents, &sibling.path).await.unwrap().content.as_deref(), Some("unrelated"));
    assert!(store.remove(Kind::Agents, &second.path, &second.revision, false).await.is_err());
    assert!(store.remove(Kind::Agents, &second.path, &first.revision, true).await.is_err());
    store.remove(Kind::Agents, &second.path, &second.revision, true).await.unwrap();
    assert!(store.read(Kind::Agents, &second.path).await.is_err());
    assert!(store.read(Kind::Agents, &sibling.path).await.is_ok());
}

#[tokio::test]
async fn native_discovery_targets_agent_files_and_preserves_legacy_config_copies() {
    let (_temp, store) = store();
    for (kind, filename, trusted) in [(Kind::Lsp, "lsp.yml", true), (Kind::Dap, "dap.json", true), (Kind::Context, "TITLE_SYSTEM.md", false), (Kind::Context, "APPEND_SYSTEM.md", false)] {
        let legacy_path = format!("config/{filename}");
        std::fs::write(store.roots().config.join(filename), "legacy").unwrap();
        let legacy = store.read(kind.clone(), &legacy_path).await.unwrap();
        assert!(!legacy.editable);
        assert_eq!(legacy.content.as_deref(), Some("legacy"));
        assert!(legacy.diagnostics.iter().any(|message| message.contains("not loaded") && message.contains(&format!("agent/{filename}"))));
        assert!(store.write(kind.clone(), &legacy_path, "overwrite", Some(&legacy.revision), trusted).await.is_err());
        assert!(store.validate_portable(&kind, &legacy_path, "legacy").await.is_err());
        let applied_path = format!("agent/{filename}");
        let saved = store.write(kind.clone(), &applied_path, "applied", None, trusted).await.unwrap();
        assert_eq!(store.read(kind.clone(), &saved.path).await.unwrap().content.as_deref(), Some("applied"));
        assert_eq!(std::fs::read_to_string(store.roots().config.join(filename)).unwrap(), "legacy");
        let inventory = store.inventory(kind).await.unwrap();
        assert!(inventory.iter().any(|item| item.path == legacy_path && !item.editable));
        assert!(inventory.iter().any(|item| item.path == applied_path && item.editable));
    }
}

#[tokio::test]
async fn invalid_content_and_untrusted_execution_preserve_existing_file() {
    let (_temp, store) = store();
    let first = store.write(Kind::Hooks, "agent/hooks/pre/check.ts", "initial", None, true).await.unwrap();
    assert!(store.write(Kind::Hooks, &first.path, "changed", Some(&first.revision), false).await.is_err());
    assert!(store.write(Kind::Hooks, &first.path, "invalid", Some(&first.revision), true).await.is_err());
    assert_eq!(store.read(Kind::Hooks, &first.path).await.unwrap().content.as_deref(), Some("initial"));
    assert!(store.write(Kind::Skills, "agent/skills/example/run.sh", "executable test fixture", None, false).await.is_err());
    assert!(store.write(Kind::Watchdog, "agent/WATCHDOG.yml", "executable test fixture", None, false).await.is_err());
}

/// Another Noli process holding the private-root lock stands in for a slow
/// commit. Saving and deleting wait for it on the blocking pool: the
/// (current-thread) runtime keeps running meanwhile (PERFORMANCE.md section 4).
#[tokio::test]
async fn held_resource_lock_and_commit_fsync_stay_off_the_async_worker() {
    use fs2::FileExt;
    let (_temp, store) = store();
    let first = store.write(Kind::Agents, "agent/agents/held.md", "first", None, false).await.unwrap();
    for remove in [false, true] {
        let lock = std::fs::OpenOptions::new().read(true).write(true).open(store.roots().agent.join(".noli-resource.lock")).unwrap();
        lock.lock_exclusive().unwrap();
        let holder = std::thread::spawn(move || { std::thread::sleep(std::time::Duration::from_millis(1500)); drop(lock); });
        let path = first.path.clone();
        let revision = if remove { store.read(Kind::Agents, &path).await.unwrap().revision } else { first.revision.clone() };
        let mutation = async {
            if remove { store.remove(Kind::Agents, &path, &revision, true).await.map(|()| None) }
            else { store.write(Kind::Agents, &path, "second", Some(&revision), false).await.map(Some) }
        };
        // The longest interval the runtime went without running the ticker,
        // including the tail up to the moment the mutation finished.
        let (last, longest) = (std::cell::Cell::new(std::time::Instant::now()), std::cell::Cell::new(std::time::Duration::ZERO));
        let gap = || { let now = std::time::Instant::now(); longest.set(longest.get().max(now - last.get())); last.set(now); };
        let ticker = async { loop { tokio::time::sleep(std::time::Duration::from_millis(20)).await; gap(); } };
        let started = std::time::Instant::now();
        let result = tokio::select! { result = mutation => result, () = ticker => unreachable!() };
        gap();
        holder.join().unwrap();
        assert!(started.elapsed() >= std::time::Duration::from_millis(1400), "the mutation must wait for the cross-process lock");
        let stalled = longest.get();
        assert!(stalled < std::time::Duration::from_secs(1), "resource commit stalled the async worker for {stalled:?} (remove={remove})");
        let written = result.unwrap();
        if remove { assert!(store.read(Kind::Agents, &path).await.is_err()); }
        else { assert_eq!(written.unwrap().revision, store.read(Kind::Agents, &path).await.unwrap().revision); }
    }
}

/// Staging (content write and fsync) runs before the private-root lock is
/// taken (#247, PERFORMANCE.md section 3): while one save is held mid-staging,
/// other saves, deletes and reads in the same store complete, and the lock
/// itself is free for another process.
#[tokio::test]
async fn native_resource_lock_staging_leaves_other_saves_and_deletes_responsive() {
    use fs2::FileExt;
    let (_temp, store) = store();
    let first = store.write(Kind::Agents, "agent/agents/staged.md", "first", None, false).await.unwrap();
    let doomed = store.write(Kind::Agents, "agent/agents/doomed.md", "doomed", None, false).await.unwrap();
    let hold = native_resources::stage_hold::hold("staged.md");
    let held = store.write(Kind::Agents, &first.path, "second", Some(&first.revision), false);
    let probes = async {
        hold.entered().await;
        tokio::time::timeout(std::time::Duration::from_secs(2), async {
            store.write(Kind::Agents, "agent/agents/other.md", "unrelated", None, false).await.unwrap();
            store.remove(Kind::Agents, &doomed.path, &doomed.revision, true).await.unwrap();
            assert_eq!(store.read(Kind::Agents, &first.path).await.unwrap().content.as_deref(), Some("first"));
        }).await.expect("a save held in staging must not block other mutations of the store");
        let lock = std::fs::File::open(store.roots().agent.join(".noli-resource.lock")).unwrap();
        lock.try_lock_exclusive().expect("the private-root lock must be free while a save stages its content");
        drop(lock);
        hold.release();
    };
    let (written, ()) = tokio::join!(held, probes);
    let written = written.unwrap();
    assert_eq!(store.read(Kind::Agents, &first.path).await.unwrap().revision, written.revision);
    assert_eq!(store.read(Kind::Agents, "agent/agents/other.md").await.unwrap().content.as_deref(), Some("unrelated"));
    assert!(store.read(Kind::Agents, &doomed.path).await.is_err());
}

/// The revision check is repeated under the private-root lock at commit, so
/// releasing the lock during staging loses no update: of two saves based on
/// the same revision only the first to commit wins, and a direct edit made
/// while a save is staging is never overwritten. Neither leaves a staged file.
#[tokio::test]
async fn native_resource_lock_commit_rechecks_revision_after_staging() {
    let (_temp, store) = store();
    let directory = store.roots().agent.join("agents");
    let staged = || std::fs::read_dir(&directory).unwrap().filter(|entry| entry.as_ref().unwrap().file_name().to_string_lossy().starts_with(".noli-")).count();
    for direct in [false, true] {
        let name = if direct { "direct.md" } else { "raced.md" };
        let first = store.write(Kind::Agents, &format!("agent/agents/{name}"), "first", None, false).await.unwrap();
        let hold = native_resources::stage_hold::hold(name);
        let held = store.write(Kind::Agents, &first.path, "held", Some(&first.revision), false);
        let race = async {
            hold.entered().await;
            if direct { std::fs::write(directory.join(name), "direct edit").unwrap(); }
            else { store.write(Kind::Agents, &first.path, "winner", Some(&first.revision), false).await.unwrap(); }
            hold.release();
        };
        let (held, ()) = tokio::join!(held, race);
        let error = held.expect_err("a save based on a superseded revision must not commit");
        assert!(error.contains("revision changed"), "{error}");
        let expected = if direct { "direct edit" } else { "winner" };
        assert_eq!(std::fs::read_to_string(directory.join(name)).unwrap(), expected);
        assert_eq!(staged(), 0, "a rejected save removes its staged file");
    }
}

#[tokio::test]
async fn opaque_environment_and_detected_credentials_never_export_content() {
    let (_temp, store) = store();
    let env = store.write(Kind::Environment, "agent/.env", "protected test fixture", None, false).await.unwrap();
    assert!(env.content.is_none());
    assert!(!env.editable, "Opaque saved content must not be presented as an empty editable file");
    let observed_env = store.read(Kind::Environment, &env.path).await.unwrap();
    assert!(observed_env.content.is_none());
    assert!(!observed_env.editable);
    let model = store.write(Kind::Models, "agent/models.yml", "protected test fixture", None, false).await.unwrap();
    let observed_model = store.read(Kind::Models, &model.path).await.unwrap();
    assert!(observed_model.content.is_none());
    assert!(!observed_model.editable);
    let normal = store.write(Kind::Agents, "agent/agents/example.md", "plain", None, false).await.unwrap();
    let inventory = store.inventory(Kind::Agents).await.unwrap();
    assert_eq!(inventory.len(), 1);
    assert_eq!(inventory[0].revision, normal.revision);
    assert!(inventory[0].content.is_none());
    assert_eq!(store.revision_optional(&Kind::Agents, &normal.path).await.unwrap(), Some(normal.revision));
    assert!(store.revision_optional(&Kind::Models, &model.path).await.is_err());
    assert!(store.revision_optional(&Kind::Environment, &env.path).await.is_err());
    assert!(store.revision_optional(&Kind::Agents, "agent/agents/missing.md").await.unwrap().is_none());
    assert!(store.validate_portable(&Kind::Agents, "agent/agents/proposed.md", "plain").await.is_ok());
    assert!(store.read(Kind::Agents, "agent/agents/proposed.md").await.is_err());
    for content in ["invalid", "protected test fixture", "executable test fixture"] {
        assert!(store.validate_portable(&Kind::Agents, "agent/agents/proposed.md", content).await.is_err());
    }
    assert!(store.validate_portable(&Kind::Hooks, "agent/hooks/pre/check.ts", "plain").await.is_err());
}

#[tokio::test]
async fn traversal_wrong_scope_and_installer_state_are_not_mutation_targets() {
    let (_temp, store) = store();
    for path in ["agent/../agents/test.md", "agent/agents/../../outside.md", "agent//agents/test.md", "agent/agents/./test.md", "agent/agents/%2e%2e.md", "agent/agents\\test.md", "/agent/agents/test.md", "config/agents/test.md", "agent/agents/.noli-test.md", "agent/config.yml"] {
        assert!(store.write(Kind::Agents, path, "plain", None, true).await.is_err(), "{path}");
    }
    assert!(store.write(Kind::Plugins, "data/plugins/package.json", "{}", None, true).await.is_err());
    assert!(store.write(Kind::Marketplaces, "config/marketplaces.json", "{}", None, true).await.is_err());
    assert!(store.write(Kind::Models, "agent/models.yml", &"x".repeat(MAX_RESOURCE_BYTES + 1), None, false).await.is_err());
}

#[tokio::test]
async fn binary_skill_assets_are_opaque_and_large_inventory_files_fail_closed() {
    let (_temp, store) = store();
    let skill = store.roots().agent.join("skills/example");
    std::fs::create_dir_all(&skill).unwrap();
    std::fs::write(skill.join("image.png"), [0xff, 0xfe]).unwrap();
    let resource = store.read(Kind::Skills, "agent/skills/example/image.png").await.unwrap();
    assert!(resource.content.is_none());
    assert!(!resource.editable);
    assert!(resource.diagnostics.iter().any(|message| message.contains("Binary asset")));
    std::fs::write(store.roots().agent.join("models.yml"), vec![0; MAX_RESOURCE_BYTES + 1]).unwrap();
    assert!(store.inventory(Kind::Models).await.is_err());
}

// Unix only: symbolic links need a privilege on Windows.
#[cfg(unix)]
#[tokio::test]
async fn symlinks_are_rejected_without_touching_external_files() {
    let (_temp, store) = store();
    let outside = tempfile::tempdir().unwrap();
    std::fs::write(outside.path().join("test.md"), "outside").unwrap();
    std::os::unix::fs::symlink(outside.path(), store.roots().agent.join("agents")).unwrap();
    assert!(store.read(Kind::Agents, "agent/agents/test.md").await.is_err());
    assert!(store.write(Kind::Agents, "agent/agents/new.md", "new", None, false).await.is_err());
    assert!(store.inventory(Kind::Agents).await.unwrap().is_empty());
    assert!(!outside.path().join("new.md").exists());
}

#[tokio::test]
async fn hardlinks_are_rejected_without_touching_external_files() {
    let (_temp, store) = store();
    let outside = tempfile::tempdir().unwrap();
    std::fs::write(outside.path().join("test.md"), "outside").unwrap();
    std::fs::create_dir(store.roots().agent.join("prompts")).unwrap();
    std::fs::write(store.roots().agent.join("prompts/plain.md"), "plain").unwrap();
    assert!(store.read(Kind::Prompts, "agent/prompts/plain.md").await.is_ok(), "negative control");
    std::fs::hard_link(outside.path().join("test.md"), store.roots().agent.join("prompts/test.md")).unwrap();
    assert!(store.read(Kind::Prompts, "agent/prompts/test.md").await.is_err());
    assert_eq!(std::fs::read_to_string(outside.path().join("test.md")).unwrap(), "outside");
}

#[derive(Debug)]
struct NeverLaunch;
#[async_trait::async_trait]
impl Launcher for NeverLaunch {
    async fn launch(&self, _: LaunchCommand) -> Result<tokio::process::Child, AgentError> { panic!("Rejected workflow dispatched a process") }
}
#[tokio::test]
async fn workflow_allowlist_requires_confirmation_trust_and_remote_safe_sources() {
    let temp = tempfile::tempdir().unwrap();
    let launcher: Arc<dyn Launcher> = Arc::new(NeverLaunch);
    let sdk = Arc::new(NativeSdk::new(launcher.clone(), temp.path().join("sdk"), temp.path().into()).unwrap());
    let workflows = NativeWorkflows::new(launcher, sdk, temp.path().into());
    assert!(workflows.execute("unknown.slash", &BTreeMap::new(), true).await.is_err());
    assert!(workflows.execute("credentials.set_key", &BTreeMap::new(), false).await.is_err());
    assert!(workflows.execute("plugins.install", &BTreeMap::from([("spec".into(), "example".into())]), true).await.is_err());
    for source in ["file:/etc/example", "/tmp/example", "../example", "https://user:pass@example.invalid/p", "https://example.invalid/p?token=example", "https://example.invalid/../p", "example --help"] {
        let parameters = BTreeMap::from([("spec".into(), source.into()), ("trust".into(), true.into())]);
        assert!(workflows.execute("plugins.install", &parameters, true).await.is_err());
    }
    assert!(workflows.execute("memory.clear", &BTreeMap::new(), false).await.is_err());
    assert!(workflows.execute("memory.save", &BTreeMap::from([("content".into(), "".into())]), true).await.is_err());
    let inventory = native_workflows::inventory();
    let save = inventory["workflows"].as_array().unwrap().iter().find(|workflow| workflow["name"] == "memory.save").unwrap();
    assert_eq!(save["fields"][0]["secret"], true);
    assert_eq!(save["fields"][1]["required"], false);
}

#[tokio::test]
async fn removed_credential_workflows_are_absent_and_never_launch() {
    let temp = tempfile::tempdir().unwrap();
    let launcher: Arc<dyn Launcher> = Arc::new(NeverLaunch);
    let sdk = Arc::new(
        NativeSdk::new(
            launcher.clone(),
            temp.path().join("sdk"),
            temp.path().into(),
        )
        .unwrap(),
    );
    let workflows = NativeWorkflows::new(launcher, sdk, temp.path().into());
    let inventory = native_workflows::inventory();
    for name in [
        "broker.status",
        "gateway.status",
        "gateway.check",
        "broker.serve",
        "gateway.serve",
    ] {
        assert!(
            !inventory["workflows"]
                .as_array()
                .unwrap()
                .iter()
                .any(|workflow| workflow["name"] == name)
        );
        for confirmed in [false, true] {
            let error = workflows
                .execute(name, &BTreeMap::new(), confirmed)
                .await
                .unwrap_err();
            assert!(error.contains("removed"));
            assert!(error.contains("Noli Gateway"));
        }
    }
}

#[derive(Debug)]
struct PrivateSdkLauncher { binary: PathBuf, agent: PathBuf, config: PathBuf }
#[async_trait::async_trait]
impl Launcher for PrivateSdkLauncher {
    async fn launch(&self, mut command: LaunchCommand) -> Result<tokio::process::Child, AgentError> {
        command.binary = Some(self.binary.clone());
        command.env_remove.extend(["OMP_PROFILE", "PI_PROFILE", "PI_CONFIG_FILES", "OMP_AUTH_BROKER_URL", "OMP_AUTH_BROKER_TOKEN"].into_iter().map(str::to_owned));
        command.env.extend([("PI_CODING_AGENT_DIR".into(), self.agent.to_string_lossy().into_owned()), ("PI_CONFIG_DIR".into(), self.config.to_string_lossy().into_owned())]);
        LocalLauncher::default().launch(command).await
    }
}
#[tokio::test]
#[ignore = "requires explicit NOLI_TEST_OMP_SDK and NOLI_TEST_BUN paths to installed official SDK/runtime"]
async fn exact_official_sdk_validates_resources_and_rejects_credentials_without_echoing_them() {
    let package = PathBuf::from(std::env::var_os("NOLI_TEST_OMP_SDK").expect("Set the exact official SDK package path"));
    let binary = PathBuf::from(std::env::var_os("NOLI_TEST_BUN").expect("Set the private embedded Bun launcher path"));
    let temp = tempfile::tempdir().unwrap();
    let agent = temp.path().join("agent"); std::fs::create_dir(&agent).unwrap();
    let launcher: Arc<dyn Launcher> = Arc::new(PrivateSdkLauncher { binary, agent: agent.clone(), config: temp.path().into() });
    let sdk = NativeSdk::new(launcher, package, temp.path().into()).unwrap();
    assert!(sdk.validate(&Kind::Models, "agent/models.yml", "providers: {}\n").await.unwrap().diagnostics.is_empty());
    let validation = sdk.validate(&Kind::Mcp, "agent/mcp.json", "{\"unknown\":true}").await.unwrap();
    assert!(!validation.diagnostics.is_empty());
    assert!(sdk.validate(&Kind::Models, "agent/models.yml", "providers:\n  fixture:\n    apiKey: nonsecret-test-fixture\n").await.unwrap().protected);
    let paths = sdk.runtime_paths().await.unwrap();
    assert_eq!(paths["agent_dir"].as_str(), agent.to_str());
    let validation = sdk.validate(&Kind::Environment, "agent/.env", "HOME=/outside\n").await.unwrap();
    assert!(!validation.diagnostics.is_empty());
    let validation = sdk.validate(&Kind::Environment, "agent/.env", "NOLI_TEST_VALUE=plain\n").await.unwrap();
    assert!(validation.diagnostics.is_empty());
    assert!(validation.protected);
}
