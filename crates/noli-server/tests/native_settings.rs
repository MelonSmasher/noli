#![allow(clippy::expect_used)]
use std::path::PathBuf;
use std::sync::Arc;
use noli_adapter_omp::{LocalLauncher,ProfileLauncher};
use noli_server::native_schema::{NativeSettingsTarget, portable_value, contains_sensitive};
use noli_server::native_settings::NativeSettingsStore;
use noli_ui_api::{NativeSettingScope,NativeSettingChange};
use serde_json::json;

#[test]
fn portability_recurses_without_confusing_models_with_files() {
    assert!(portable_value("modelRoles",&json!({"default":"openai/gpt-5","slow":"anthropic/claude"})));
    assert!(!portable_value("modelRoles",&json!({"default":{"apiToken":"do-not-copy"}})));
    assert!(!portable_value("enabledModels",&json!([{ "paths":["relative-project"],"models":["openai/gpt-5"]}])));
    assert!(!portable_value("memory.apiUrl",&json!("example.local")));
    assert!(!portable_value("extensions",&json!(["approved-package"])));
    assert!(!portable_value("skills.customDirectories",&json!(["relative-project"])));
    assert!(contains_sensitive(&json!({"nested":[{"authorization":"hidden"}]})));
    assert!(!portable_value("policy",&json!({"nested":[{"authorization":"hidden"}]})));
    assert!(contains_sensitive(&json!({"nested":[{"apiKey":"hidden"}]})));
}
#[tokio::test]
async fn private_state_restarts_without_replacing_identity_or_requiring_mesh() {
    let dir=tempfile::tempdir().expect("temp");
    let first=NativeSettingsStore::open(dir.path(),"local-server-id".into()).expect("open");
    let identity=first.identity().await.expect("identity");
    assert!(first.status().await.group_id.is_none());drop(first);
    let restarted=NativeSettingsStore::open(dir.path(),"local-server-id".into()).expect("restart");
    assert_eq!(identity,restarted.identity().await.expect("identity"));
    assert!(NativeSettingsStore::open(dir.path(),"different-server-id".into()).is_err());
}
/// Parent/CI runs with exact managed official SDK and compiled OMP; no system executable fallback.
#[tokio::test]
#[ignore = "requires NOLI_NATIVE_TEST_OMP and NOLI_NATIVE_TEST_SDK exact official release fixtures"]
async fn real_native_persistence_inherit_default_drift_and_restart() {
    let binary=PathBuf::from(std::env::var_os("NOLI_NATIVE_TEST_OMP").expect("managed binary"));
    let sdk=PathBuf::from(std::env::var_os("NOLI_NATIVE_TEST_SDK").expect("official SDK"));
    let dir=tempfile::tempdir().expect("temp");let agent=dir.path().join("profiles/native-test/agent");std::fs::create_dir_all(&agent).expect("agent");
    std::fs::write(agent.join("noli-empty.yml"),"{}\n").expect("private empty overlay");
    let launcher=Arc::new(ProfileLauncher {launcher:Arc::new(LocalLauncher::default()),binary,sdk_root:sdk.clone(),root:dir.path().into(),profile:"native-test".into(),config_files:vec![],tool_path:None,sdk:true});
    let target=NativeSettingsTarget {profile_id:"logical-profile".into(),runtime_version:None,agent_dir:agent.clone(),cwd:dir.path().into(),sdk_root:sdk,launcher,locks:Default::default()};
    let store=NativeSettingsStore::open(dir.path(),"local-a".into()).expect("open");
    let peer=NativeSettingsStore::open(&dir.path().join("peer"),"local-b".into()).expect("peer");
    store.authorize("mesh-b".into(),peer.identity().await.expect("identity"),"group".into(),"B".into(),true).await.expect("authorize");
    let snapshot=store.snapshot(&target).await.expect("snapshot");
    for key in ["modelRoles", "retry.maxRetries", "retry.fallbackChains"] {
        let error = store
            .apply(
                &target,
                NativeSettingScope::Machine,
                vec![NativeSettingChange::Set {
                    key: key.into(),
                    value: json!({}),
                }],
                &snapshot.revision,
            )
            .await
            .expect_err("Noli routing is owned");
        assert_eq!(error, "Managed by Noli routing");
    }
    for id in ["plugin:omp-noli", "extension-module:src"] {
        assert!(
            store
                .apply(
                    &target,
                    NativeSettingScope::Machine,
                    vec![NativeSettingChange::Set {
                        key: "disabledExtensions".into(),
                        value: json!([id])
                    }],
                    &snapshot.revision
                )
                .await
                .is_err()
        );
    }
    assert!(!std::fs::read_to_string(agent.join("config.yml")).unwrap_or_default().contains("omp-noli"));
    let snapshot=store.apply(&target, NativeSettingScope::Machine, vec![NativeSettingChange::Set { key:"disabledExtensions".into(), value:json!(["skill:custom-disabled"]) }], &snapshot.revision).await.expect("custom skills can be disabled");
    assert_eq!(snapshot.settings.iter().find(|s|s.key=="disabledExtensions").expect("extension controls").saved, Some(json!(["skill:custom-disabled"])));
    let snapshot=store.apply(&target,NativeSettingScope::Global,vec![NativeSettingChange::Set {key:"compaction.reserveTokens".into(),value:json!(7)}],&snapshot.revision).await.expect("global");
    assert_eq!(snapshot.settings.iter().find(|s|s.key=="compaction.reserveTokens").expect("setting").saved,Some(json!(7)));
    let snapshot=store.apply(&target,NativeSettingScope::Machine,vec![NativeSettingChange::Set {key:"compaction.reserveTokens".into(),value:json!(2)}],&snapshot.revision).await.expect("machine");
    assert_eq!(snapshot.settings.iter().find(|s|s.key=="compaction.reserveTokens").expect("setting").source,"machine");
    let snapshot=store.apply(&target,NativeSettingScope::Machine,vec![NativeSettingChange::Default {key:"compaction.reserveTokens".into()}],&snapshot.revision).await.expect("default");
    let default= snapshot.settings.iter().find(|s|s.key=="compaction.reserveTokens").expect("setting").value.clone();assert_ne!(default,Some(json!(7)));
    let snapshot=store.apply(&target,NativeSettingScope::Machine,vec![NativeSettingChange::Inherit {key:"compaction.reserveTokens".into()}],&snapshot.revision).await.expect("inherit");
    assert_eq!(snapshot.settings.iter().find(|s|s.key=="compaction.reserveTokens").expect("setting").value,Some(json!(7)));
    std::fs::write(agent.join("config.yml"),"compaction:\n  reserveTokens: 9\nunrelatedNativeData: preserved\n").expect("direct drift");
    let snapshot=store.snapshot(&target).await.expect("drift");assert_eq!(snapshot.settings.iter().find(|s|s.key=="compaction.reserveTokens").expect("setting").status,"drift");
    let snapshot=store.apply(&target,NativeSettingScope::Machine,vec![NativeSettingChange::Set {key:"compaction.reserveTokens".into(),value:json!(4)}],&snapshot.revision).await.expect("explicit drift overwrite");
    assert_eq!(snapshot.settings.iter().find(|s|s.key=="compaction.reserveTokens").expect("setting").value,Some(json!(4)));
    assert!(std::fs::read_to_string(agent.join("config.yml")).expect("config").contains("unrelatedNativeData"));
    drop(store);let recovered=NativeSettingsStore::open(dir.path(),"local-a".into()).expect("restart");
    assert_eq!(recovered.reconcile(&target).await.expect("recover").settings.iter().find(|s|s.key=="compaction.reserveTokens").expect("setting").value,Some(json!(4)));
}

#[tokio::test]
#[ignore = "requires NOLI_NATIVE_TEST_OMP and NOLI_NATIVE_TEST_SDK exact official release fixtures"]
async fn native_search_entry_preserves_chat_roles_and_rejects_model_routes() {
    let binary = PathBuf::from(std::env::var_os("NOLI_NATIVE_TEST_OMP").expect("managed binary"));
    let sdk = PathBuf::from(std::env::var_os("NOLI_NATIVE_TEST_SDK").expect("official SDK"));
    let dir = tempfile::tempdir().expect("temp");
    let agent = dir.path().join("profiles/search-test/agent");
    std::fs::create_dir_all(&agent).expect("agent");
    std::fs::write(agent.join("noli-empty.yml"), "{}\n").expect("overlay");
    std::fs::write(agent.join("config.yml"), "modelRoles:\n  default: noli-fixture/chat\n  web: web/firecrawl\n").expect("initial roles");
    let launcher = Arc::new(ProfileLauncher { launcher: Arc::new(LocalLauncher::default()), binary, sdk_root: sdk.clone(), root: dir.path().into(), profile: "search-test".into(), config_files: vec![], tool_path: None, sdk: true });
    let target = NativeSettingsTarget { profile_id: "search-test".into(), runtime_version: None, agent_dir: agent.clone(), cwd: dir.path().into(), sdk_root: sdk, launcher, locks: Default::default() };
    let store = NativeSettingsStore::open(dir.path(), "search-machine".into()).expect("store");
    let snapshot = store.snapshot(&target).await.expect("snapshot");
    let snapshot = store.apply(&target, NativeSettingScope::Machine, vec![NativeSettingChange::Set { key: "modelRoles.web".into(), value: json!("web/searxng") }], &snapshot.revision).await.expect("search preference");
    let search = snapshot.settings.iter().find(|setting| setting.key == "modelRoles.web").expect("web entry");
    assert_eq!(search.saved, Some(json!("web/searxng")));
    assert_eq!(search.value, Some(json!("web/searxng")));
    assert_eq!(search.status, "applied");
    let roles = snapshot.settings.iter().find(|setting| setting.key == "modelRoles").expect("roles");
    assert_eq!(roles.saved, Some(json!({"default":"noli-fixture/chat","web":"web/searxng"})));
    for invalid in ["openai/gpt-5", "noli-fixture/chat", "@default", "web/not-a-service"] {
        assert!(store.apply(&target, NativeSettingScope::Machine, vec![NativeSettingChange::Set { key: "modelRoles.web".into(), value: json!(invalid) }], &snapshot.revision).await.is_err());
    }
    drop(store);
    let store = NativeSettingsStore::open(dir.path(), "search-machine".into()).expect("restart");
    let peer = NativeSettingsStore::open(&dir.path().join("peer"), "search-peer".into()).expect("peer");
    store.authorize("mesh-peer".into(), peer.identity().await.expect("identity"), "search-group".into(), "Peer".into(), true).await.expect("sync authorization");
    let snapshot = store.reconcile(&target).await.expect("reconcile");
    assert_eq!(snapshot.settings.iter().find(|setting| setting.key == "modelRoles.web").unwrap().value, Some(json!("web/searxng")));
    let snapshot = store.apply(&target, NativeSettingScope::Machine, vec![NativeSettingChange::Default { key: "modelRoles.web".into() }], &snapshot.revision).await.expect("unset native default");
    let search = snapshot.settings.iter().find(|setting| setting.key == "modelRoles.web").unwrap();
    assert_eq!(search.value, None);
    assert!(search.machine_override);
    assert!(!search.global_override);
    let snapshot = store.apply(&target, NativeSettingScope::Global, vec![NativeSettingChange::Set { key: "modelRoles.web".into(), value: json!("web/firecrawl") }], &snapshot.revision).await.expect("global search preference");
    let search = snapshot.settings.iter().find(|setting| setting.key == "modelRoles.web").unwrap();
    assert_eq!(search.global, Some(json!("web/firecrawl")));
    assert_eq!(search.value, None);
    assert!(search.machine_override && search.global_override);
    let snapshot = store.apply(&target, NativeSettingScope::Machine, vec![NativeSettingChange::Inherit { key: "modelRoles.web".into() }], &snapshot.revision).await.expect("inherit");
    let search = snapshot.settings.iter().find(|setting| setting.key == "modelRoles.web").unwrap();
    assert!(!search.machine_override && search.global_override);
    assert_eq!(search.value, Some(json!("web/firecrawl")));
    let snapshot = store.apply(&target, NativeSettingScope::Global, vec![NativeSettingChange::Inherit { key: "modelRoles.web".into() }], &snapshot.revision).await.expect("clear global preference");
    let search = snapshot.settings.iter().find(|setting| setting.key == "modelRoles.web").unwrap();
    assert!(!search.machine_override && !search.global_override);
    let roles = snapshot.settings.iter().find(|setting| setting.key == "modelRoles").unwrap();
    assert_eq!(roles.saved, Some(json!({"default":"noli-fixture/chat"})));
}

/// Exact SDK persistence plus a fresh real OMP process, without a model request or tool report.
#[tokio::test]
#[ignore = "requires NOLI_NATIVE_TEST_OMP and NOLI_NATIVE_TEST_SDK exact official release fixtures"]
async fn real_native_consent_adoption_allows_fresh_sessions() {
    use noli_adapter_omp::{LaunchCommand, Launcher, OmpAdapter, OmpConfig};
    use noli_protocol::{Agent, ApprovalPolicy, Operation, SessionConfig};
    use tokio::io::AsyncWriteExt;
    let binary = PathBuf::from(std::env::var_os("NOLI_NATIVE_TEST_OMP").expect("managed binary"));
    let sdk = PathBuf::from(std::env::var_os("NOLI_NATIVE_TEST_SDK").expect("official SDK"));
    let dir = tempfile::tempdir().expect("scratch profile");
    let agent = dir.path().join("profiles/consent-test/agent");
    std::fs::create_dir_all(&agent).expect("agent directory");
    std::fs::write(agent.join("config.yml"), "dev:\n  autoqaConsent: unset\n").expect("unset consent baseline");
    std::fs::write(agent.join("noli-empty.yml"), "{}\n").expect("overlay");
    std::fs::write(agent.join("models.yml"), json!({"providers":{"consent-smoke":{"baseUrl":"http://127.0.0.1:9/v1","api":"openai-completions","auth":"none","models":[{"id":"offline","name":"Offline","reasoning":false,"input":["text"],"cost":{"input":0,"output":0,"cacheRead":0,"cacheWrite":0},"contextWindow":32768,"maxTokens":1024}]}}}).to_string()).expect("offline model metadata");
    let launcher = Arc::new(ProfileLauncher { launcher:Arc::new(LocalLauncher::default()), binary, sdk_root:sdk.clone(), root:dir.path().into(), profile:"consent-test".into(), config_files:vec![], tool_path:None, sdk:true });
    let target = NativeSettingsTarget { profile_id:"consent-test".into(), runtime_version:Some("exact-installed-fixture".into()), agent_dir:agent.clone(), cwd:dir.path().into(), sdk_root:sdk.clone(), launcher:launcher.clone(), locks:Default::default() };
    let store = NativeSettingsStore::open(dir.path(), "consent-machine".into()).expect("store");
    store.reconcile(&target).await.expect("materialized unset baseline");
    for answer in ["granted", "denied"] {
        // Write with OMP's official registry, generation checks and flush, not Noli's desired state.
        let mut child = launcher.launch(LaunchCommand { binary:None, args:vec!["--eval".into(), noli_server::native_schema::NATIVE_SETTINGS_DRIVER.into()], working_dir:dir.path().into(), env:vec![], env_remove:vec![] }).await.expect("native SDK host");
        let input = json!({"action":"write","changes":[{"key":"dev.autoqaConsent","mode":"set","value":answer}],"configFiles":[],"sdkRoot":sdk,"agentDir":agent,"cwd":dir.path()});
        let mut stdin = child.stdin.take().expect("SDK stdin");
        stdin.write_all(input.to_string().as_bytes()).await.expect("native change");
        drop(stdin);
        let output = child.wait_with_output().await.expect("native SDK exit");
        assert!(output.status.success(), "official native write failed: {}", String::from_utf8_lossy(&output.stderr));
        let snapshot = store.reconcile(&target).await.expect("adopt native answer");
        let consent = snapshot.settings.iter().find(|setting| setting.key == "dev.autoqaConsent").expect("consent setting");
        assert_eq!(consent.machine, Some(json!(answer)));
        assert_eq!(consent.saved, Some(json!(answer)));
        assert_eq!(consent.status, "adopted");
        assert!(snapshot.sync.pending_profiles.is_empty());
        assert!(!consent.global_override);
        let mut session_launcher = (*launcher).clone();
        session_launcher.sdk = false;
        let adapter = OmpAdapter::with_launcher(Arc::new(session_launcher), OmpConfig::default());
        tokio::time::timeout(std::time::Duration::from_secs(60), adapter.execute(Operation::Start { config:SessionConfig { working_dir:dir.path().into(), env:vec![], approval:ApprovalPolicy::AgentDefault, model:Some("consent-smoke/offline".into()), thinking:None } })).await.expect("fresh native startup deadline").expect("fresh native session starts");
        adapter.execute(Operation::Stop).await.expect("stop native session");
        assert!(!dir.path().join("autoqa.db").exists(), "session startup must not submit a tool report");
    }
}
