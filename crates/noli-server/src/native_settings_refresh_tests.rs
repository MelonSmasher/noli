#![allow(clippy::expect_used)]
use super::*;
use std::sync::{
    Arc,
    atomic::{AtomicBool, AtomicUsize, Ordering},
};
use tokio::sync::Notify;

#[derive(Debug, Default)]
struct ControlledLauncher {
    launches: AtomicUsize,
    fail_write: AtomicBool,
    replace_after_write: AtomicBool,
    hold: AtomicBool,
    entered: Notify,
    hold_launch: AtomicUsize,
    credentials: AtomicBool,
    release: Notify,
}
#[async_trait::async_trait]
impl noli_adapter_omp::Launcher for ControlledLauncher {
    async fn launch(
        &self,
        _command: noli_adapter_omp::LaunchCommand,
    ) -> std::result::Result<tokio::process::Child, noli_protocol::AgentError> {
        let launch=self.launches.fetch_add(1, Ordering::SeqCst)+1;
        if self.hold.swap(false, Ordering::SeqCst) || self.hold_launch.load(Ordering::SeqCst)==launch {
            self.entered.notify_one();
            self.release.notified().await;
        }
        // A deterministic process speaks the actual stdin/stdout driver contract. Native writes
        // mutate a scratch file, letting metadata and crash-retry checks exercise real I/O.
        let script = r#"import json,sys,pathlib
q=json.load(sys.stdin)
p=pathlib.Path(q['agentDir'])/'config.yml'
v=json.loads(p.read_text()) if p.exists() else {}
if q['action']=='validate':
 print(json.dumps(q['changes']));sys.exit(0)
if q['action']=='write':
 if sys.argv[1]=='fail':sys.exit(1)
 for c in q['changes']:
  previous=v.get(c['key'])
  if c.get('check') and previous!=c.get('previous'):sys.exit(1)
  if c['mode']=='set':v[c['key']]=c['value']
  else:v.pop(c['key'],None)
 p.write_text(json.dumps(v))
 (p.parent/'writes').open('a',newline='').write('write\n')
s=v.get('notifications.enabled')
defs=[dict(key='notifications.enabled',label='Notifications',description='Show notifications.',value_type='boolean',choices=[],default=True,effective=True if s is None else s,saved=s,provenance='default' if s is None else 'global')]
for key,default,kind in [('dev.autoqaConsent','unset','enum'),('tools.approvalMode','never','enum'),('disabledExtensions',[],'array'),('skills.customDirectories',[],'array'),('hooks',{},'object'),('modelRoles',{},'object'),('shellPath','/bin/sh','string')]:
 if key in v:
  s=v[key]
  defs.append(dict(key=key,label=key,description='Drift fixture.',value_type=kind,choices=['unset','granted','denied'] if key=='dev.autoqaConsent' else [],default=default,effective=s,saved=s,provenance='global'))
if sys.argv[3]=='credentials':
 s=v.get('auth.broker.token')
 defs.append(dict(key='auth.broker.token',label='Token',description='Credential fixture.',value_type='string',choices=[],default=None,effective=s,saved=s,provenance='global',credential=True))
print(json.dumps(defs))
if q['action']=='write' and sys.argv[2]=='replace':p.write_text(json.dumps({'notifications.enabled':True}))
"#;
        tokio::process::Command::new(crate::test_support::PYTHON)
            .arg("-c")
            .arg(script)
            .arg(if self.fail_write.load(Ordering::SeqCst) {
                "fail"
            } else {
                "ok"
            })
            .arg(if self.replace_after_write.load(Ordering::SeqCst) {
                "replace"
            } else {
                "stable"
            })
            .arg(if self.credentials.load(Ordering::SeqCst) { "credentials" } else { "ordinary" })
            .stdin(std::process::Stdio::piped())
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::piped())
            .kill_on_drop(true)
            .spawn()
            .map_err(|error| noli_protocol::AgentError::Input {
                message: error.to_string(),
            })
    }
}
fn fixture() -> (
    tempfile::TempDir,
    Arc<NativeSettingsStore>,
    NativeSettingsTarget,
    Arc<ControlledLauncher>,
) {
    let dir = tempfile::tempdir().expect("scratch state");
    let agent = dir.path().join("agent");
    std::fs::create_dir(&agent).expect("scratch agent");
    let launcher = Arc::new(ControlledLauncher::default());
    let target = NativeSettingsTarget {
        profile_id: "active-a".into(),
        runtime_version: Some("fixture".into()),
        agent_dir: agent,
        cwd: dir.path().into(),
        sdk_root: dir.path().join("sdk"),
        launcher: launcher.clone(),
        locks: BTreeMap::new(),
    };
    let store =
        Arc::new(NativeSettingsStore::open(dir.path(), "refresh-test".into()).expect("store"));
    (dir, store, target, launcher)
}
async fn observed(
    store: &NativeSettingsStore,
    target: &NativeSettingsTarget,
) -> SettingsObservation {
    let SettingsRefresh::Discover(ticket) =
        store.prepare_refresh(target, true).await.expect("prepare")
    else {
        panic!("forced discovery");
    };
    store
        .discover_refresh(target, ticket)
        .await
        .expect("discover")
}
async fn retain_pending(store: &NativeSettingsStore, target: &NativeSettingsTarget) {
    let mut state = store.state.lock().await;
    let mut next = state.clone();
    let p = next.profiles.entry(target.profile_id.clone()).or_default();
    p.machine.insert(
        "notifications.enabled".into(),
        DesiredValue::Set(json!(false)),
    );
    p.pending.insert("notifications.enabled".into());
    next.revision = revision();
    store.publish(&mut state, next).expect("retain desired");
}

#[tokio::test]
async fn unchanged_reconcile_and_forced_recovery_do_not_publish() {
    let (_dir, store, target, launcher) = fixture();
    let initial = store.reconcile(&target).await.expect("initial");
    let before = noli_platform::fs::Stamp::of_path(&store.path, true).expect("state metadata");
    let launches = launcher.launches.load(Ordering::SeqCst);
    for _ in 0..3 {
        assert_eq!(
            store.reconcile(&target).await.expect("cached").revision,
            initial.revision
        );
    }
    assert_eq!(launcher.launches.load(Ordering::SeqCst), launches);
    let observation = observed(&store, &target).await;
    assert_eq!(
        store
            .commit_refresh(&target, observation)
            .await
            .expect("full unchanged recovery")
            .revision,
        initial.revision
    );
    let after = noli_platform::fs::Stamp::of_path(&store.path, true).expect("state metadata");
    assert_eq!((before.id, before.modified), (after.id, after.modified));
    // Advance the cache timestamp deterministically without sleeping or a test-util feature.
    store
        .metadata
        .lock()
        .expect("cache")
        .get_mut(&target.profile_id)
        .expect("entry")
        .read_at = tokio::time::Instant::now() - std::time::Duration::from_secs(60);
    assert!(matches!(
        store
            .prepare_refresh(&target, false)
            .await
            .expect("bounded secondary recovery"),
        SettingsRefresh::Discover(_)
    ));
    std::fs::write(
        target.agent_dir.join("config.yml"),
        b"{\"notifications.enabled\":false}",
    )
    .expect("external write");
    assert_eq!(
        store
            .reconcile(&target)
            .await
            .expect("external recovery")
            .settings[0]
            .saved,
        Some(json!(false))
    );
}

#[tokio::test]
async fn discovery_does_not_lock_store_or_lose_newer_pending() {
    let (_dir, store, target, launcher) = fixture();
    store.reconcile(&target).await.expect("initial");
    launcher.hold.store(true, Ordering::SeqCst);
    let task = tokio::spawn({
        let store = store.clone();
        let target = target.clone();
        async move { observed(&store, &target).await }
    });
    launcher.entered.notified().await;
    // This acquisition must complete while the SDK read is deliberately held.
    tokio::time::timeout(
        std::time::Duration::from_secs(2),
        retain_pending(&store, &target),
    )
    .await
    .expect("foreground store remains available");
    let newer = store.state.lock().await.revision.clone();
    assert_eq!(
        store
            .cached_snapshot(&target)
            .await
            .expect("cache while reading")
            .expect("snapshot")
            .settings[0]
            .status,
        "pending"
    );
    launcher.release.notify_one();
    let observation = task.await.expect("discovery task");
    assert!(store.commit_refresh(&target, observation).await.is_err());
    let state = store.state.lock().await;
    assert_eq!(state.revision, newer);
    assert!(
        state.profiles[&target.profile_id]
            .pending
            .contains("notifications.enabled")
    );
    assert_eq!(
        state.profiles[&target.profile_id].machine["notifications.enabled"],
        DesiredValue::Set(json!(false))
    );
}

#[tokio::test]
async fn active_aba_target_identity_and_external_generation_reject_stale_reads() {
    let (_dir, store, target, _launcher) = fixture();
    store.set_active_environment(&target.profile_id).await;
    store.reconcile(&target).await.expect("initial");
    let observation = observed(&store, &target).await;
    store.set_active_environment("active-b").await;
    store.set_active_environment(&target.profile_id).await;
    assert!(store.commit_refresh(&target, observation).await.is_err());
    let observation = observed(&store, &target).await;
    let mut replacement = target.clone();
    replacement.cwd = target.cwd.join("other");
    assert!(
        store
            .commit_refresh(&replacement, observation)
            .await
            .is_err()
    );
    let observation = observed(&store, &target).await;
    let revision = store.state.lock().await.revision.clone();
    std::fs::write(target.agent_dir.join("config.yaml"), b"{}\n").expect("external generation");
    assert!(store.commit_refresh(&target, observation).await.is_err());
    assert_eq!(store.state.lock().await.revision, revision);
}

#[tokio::test]
async fn generation_change_during_discovery_is_rejected() {
    let (_dir, store, target, launcher) = fixture();
    let SettingsRefresh::Discover(ticket) =
        store.prepare_refresh(&target, true).await.expect("prepare")
    else {
        panic!("discover");
    };
    launcher.hold.store(true, Ordering::SeqCst);
    let task = tokio::spawn({
        let store = store.clone();
        let target = target.clone();
        async move { store.discover_refresh(&target, ticket).await }
    });
    launcher.entered.notified().await;
    std::fs::write(target.agent_dir.join("config.yml"), b"{}").expect("external write");
    launcher.release.notify_one();
    assert!(task.await.expect("discovery").is_err());
    assert!(
        store
            .cached_snapshot(&target)
            .await
            .expect("cache")
            .is_none()
    );
}

#[tokio::test]
async fn pending_write_failure_retries_and_post_write_ack_failure_is_idempotent() {
    let (_dir, store, target, launcher) = fixture();
    store.reconcile(&target).await.expect("initial");
    retain_pending(&store, &target).await;
    launcher.fail_write.store(true, Ordering::SeqCst);
    let failed = store
        .reconcile(&target)
        .await
        .expect("retained application error");
    assert_eq!(failed.settings[0].status, "incompatible");
    assert!(
        store.state.lock().await.profiles[&target.profile_id]
            .pending
            .contains("notifications.enabled")
    );
    launcher.fail_write.store(false, Ordering::SeqCst);
    // Adoption is already durable, so the next publication is materialization acknowledgement.
    store.persist_fault.store(1, Ordering::SeqCst);
    assert!(store.reconcile(&target).await.is_err());
    assert!(
        store.state.lock().await.profiles[&target.profile_id]
            .pending
            .contains("notifications.enabled")
    );
    assert_eq!(
        serde_json::from_slice::<Value>(
            &std::fs::read(target.agent_dir.join("config.yml")).expect("native write survived")
        )
        .expect("native fixture")["notifications.enabled"],
        json!(false)
    );
    let recovered = store.reconcile(&target).await.expect("idempotent retry");
    assert_eq!(recovered.settings[0].saved, Some(json!(false)));
    assert_eq!(recovered.settings[0].status, "applied");
    assert!(
        store.state.lock().await.profiles[&target.profile_id]
            .pending
            .is_empty()
    );
}

#[tokio::test]
async fn adoption_failure_prevents_native_write_and_post_rename_memory_matches_disk() {
    let (_dir, store, target, launcher) = fixture();
    retain_pending(&store, &target).await;
    let before = std::fs::read(&store.path).expect("old disk");
    let before_revision = store.state.lock().await.revision.clone();
    store.persist_fault.store(1, Ordering::SeqCst);
    assert!(store.reconcile(&target).await.is_err());
    assert_eq!(std::fs::read(&store.path).expect("unchanged disk"), before);
    assert_eq!(store.state.lock().await.revision, before_revision);
    assert!(!target.agent_dir.join("config.yml").exists());
    assert_eq!(launcher.launches.load(Ordering::SeqCst), 1);
    store.persist_fault.store(2, Ordering::SeqCst);
    assert!(store.reconcile(&target).await.is_err());
    let disk: State = serde_json::from_slice(&std::fs::read(&store.path).expect("committed disk"))
        .expect("state");
    let memory = store.state.lock().await;
    assert_eq!(memory.revision, disk.revision);
    assert!(memory.profiles == disk.profiles);
    assert!(
        memory.profiles[&target.profile_id]
            .pending
            .contains("notifications.enabled")
    );
    assert!(!target.agent_dir.join("config.yml").exists());
}

#[test]
fn metadata_cache_removes_recursive_credentials_and_keeps_sensitive_classification() {
    let defs = vec![NativeDefinition {
        key: "providerOptions".into(),
        label: String::new(),
        description: String::new(),
        value_type: "object".into(),
        choices: vec![json!({"apiKey":"fixture"})],
        default: Some(json!({"token":"fixture"})),
        effective: Some(json!({"nested":{"password":"fixture"}})),
        saved: Some(json!({"nested":{"password":"fixture"}})),
        provenance: "global".into(),
        credential: false,
        protocol_default: vec![],
    }];
    let safe = sanitized_definitions(&defs);
    assert!(safe[0].credential);
    assert!(secret(&safe[0]));
    assert!(safe[0].choices.is_empty());
    assert!(safe[0].default.is_none() && safe[0].effective.is_none() && safe[0].saved.is_none());
}

#[tokio::test]
async fn known_secondary_sources_trigger_refresh_and_reentry_rejects_drift() {
    let (_dir, store, target, launcher) = fixture();
    store.reconcile(&target).await.expect("initial");
    let paths = [
        ".omp/config.yml",
        ".omp/settings.json",
        ".claude/settings.json",
        ".codex/config.toml",
        ".cursor/settings.json",
        ".gemini/settings.json",
        "opencode.json",
        "opencode.jsonc",
        ".opencode/opencode.json",
        ".opencode/opencode.jsonc",
    ];
    for name in paths {
        let path = target.cwd.join(name);
        std::fs::create_dir_all(path.parent().expect("parent")).expect("project source directory");
        std::fs::write(&path, b"{}").expect("new known source");
        let launches = launcher.launches.load(Ordering::SeqCst);
        assert!(
            matches!(
                store
                    .prepare_refresh(&target, false)
                    .await
                    .expect("metadata poll"),
                SettingsRefresh::Discover(_)
            ),
            "{name}"
        );
        store.reconcile(&target).await.expect("secondary recovery");
        assert!(launcher.launches.load(Ordering::SeqCst) > launches);
    }
    let observation = observed(&store, &target).await;
    std::fs::write(
        target.cwd.join(".claude/settings.json"),
        b"{\"changed\":true}",
    )
    .expect("secondary drift after discovery");
    assert!(store.commit_refresh(&target, observation).await.is_err());
}

#[tokio::test]
async fn cache_never_retains_launcher_activation_lease() {
    let (_dir, store, target, launcher) = fixture();
    let references = Arc::strong_count(&launcher);
    store.reconcile(&target).await.expect("refresh");
    assert_eq!(Arc::strong_count(&launcher), references);
    assert!(
        store
            .cached_snapshot(&target)
            .await
            .expect("cache")
            .is_some()
    );
    assert_eq!(Arc::strong_count(&launcher), references);
}

#[tokio::test]
async fn postwrite_external_replacement_never_acknowledges_stale_definitions() {
    let (_dir, store, target, launcher) = fixture();
    store.reconcile(&target).await.expect("initial");
    let cached_revision = store
        .cached_snapshot(&target)
        .await
        .expect("cache")
        .expect("snapshot")
        .revision;
    retain_pending(&store, &target).await;
    launcher.replace_after_write.store(true, Ordering::SeqCst);
    assert!(store.reconcile(&target).await.is_err());
    let state = store.state.lock().await;
    assert!(
        state.profiles[&target.profile_id]
            .pending
            .contains("notifications.enabled")
    );
    assert_eq!(
        state.profiles[&target.profile_id].materialized["notifications.enabled"],
        None
    );
    drop(state);
    let cached = store
        .cached_snapshot(&target)
        .await
        .expect("old cache available")
        .expect("snapshot");
    assert_ne!(cached.revision, cached_revision);
    assert_eq!(cached.settings[0].saved, None);
    assert_eq!(
        serde_json::from_slice::<Value>(
            &std::fs::read(target.agent_dir.join("config.yml")).expect("external replacement")
        )
        .expect("config")["notifications.enabled"],
        json!(true)
    );
}

async fn wait_for_slow_native(launcher:&ControlledLauncher) {
    tokio::time::timeout(std::time::Duration::from_secs(5),launcher.entered.notified()).await.expect("native runner entered");
}

async fn prompt_settings_reads(store:&Arc<NativeSettingsStore>,target:&NativeSettingsTarget,label:&str) {
    let started=std::time::Instant::now();
    tokio::time::timeout(std::time::Duration::from_millis(250),async {
        store.status().await;
        let state=store.state.lock().await;
        let held=std::time::Instant::now();
        std::hint::black_box(sync_status(&state));
        drop(state);
        eprintln!("{label}: status critical-section state lock held {:?}, without retaining it across the paused SDK call",held.elapsed());
        assert!(store.cached_snapshot(target).await.expect("cached read").is_some());
        assert!(store.state.try_lock().is_ok(),"membership try-lock while native child waits");
        let store=store.clone();
        tokio::task::spawn_blocking(move || store.with_gateway_membership(|membership| assert!(membership.group_id.is_none()))).await.expect("blocking membership read");
    }).await.expect("status, cached snapshot and Gateway membership remain prompt");
    eprintln!("{label}: all status/cache/Gateway reads completed in {:?} while native validation remained held",started.elapsed());
}

#[tokio::test]
async fn native_settings_lock_baseline_hold_measurement() {
    let (_dir,store,target,launcher)=fixture();
    launcher.hold.store(true,Ordering::SeqCst);
    // Reproduce the former critical section exactly: state spans native validation.
    let task=tokio::spawn({ let store=store.clone();async move {
        let guard=store.state.lock().await;
        let held=std::time::Instant::now();
        run_native(&target,"validate",vec![]).await.expect("baseline validation");
        drop(guard);held.elapsed()
    }});
    wait_for_slow_native(&launcher).await;
    assert!(tokio::time::timeout(std::time::Duration::from_millis(200),store.status()).await.is_err());
    launcher.release.notify_one();
    let held=task.await.expect("baseline task");
    assert!(held>=std::time::Duration::from_millis(200));
    eprintln!("before: former validation critical-section state lock held {held:?}");
}

#[tokio::test]
async fn native_settings_lock_apply_validation_reads_and_concurrent_revision() {
    for conflict in [false,true] {
        let (_dir,store,target,launcher)=fixture();
        let snapshot=store.reconcile(&target).await.expect("initial cache");
        launcher.hold_launch.store(launcher.launches.load(Ordering::SeqCst)+2,Ordering::SeqCst);
        let task=tokio::spawn({let store=store.clone();let target=target.clone();async move {
            store.apply(&target,NativeSettingScope::Machine,vec![NativeSettingChange::Set {key:"notifications.enabled".into(),value:json!(true)}],&snapshot.revision).await
        }});
        wait_for_slow_native(&launcher).await;
        prompt_settings_reads(&store,&target,"after apply").await;
        let newer=if conflict {retain_pending(&store,&target).await;Some(store.state.lock().await.revision.clone())} else {None};
        launcher.release.notify_one();
        let result=task.await.expect("apply worker");
        if let Some(newer)=newer {
            assert_eq!(result.expect_err("stale apply"),"Settings changed; refresh before saving.");
            let state=store.state.lock().await;
            assert_eq!(state.revision,newer);
            assert_eq!(state.profiles[&target.profile_id].machine["notifications.enabled"],DesiredValue::Set(json!(false)));
        } else {result.expect("uncontended apply");}
    }
}

#[tokio::test]
async fn native_settings_lock_commit_refresh_validation_reads_and_concurrent_epoch() {
    for conflict in [false,true] {
        let (_dir,store,target,launcher)=fixture();
        store.reconcile(&target).await.expect("initial cache");
        retain_pending(&store,&target).await;
        let observation=observed(&store,&target).await;
        launcher.hold.store(true,Ordering::SeqCst);
        let task=tokio::spawn({let store=store.clone();let target=target.clone();async move {store.commit_refresh(&target,observation).await}});
        wait_for_slow_native(&launcher).await;
        prompt_settings_reads(&store,&target,"after commit_refresh").await;
        if conflict {store.set_active_environment("other-environment").await;}
        launcher.release.notify_one();
        let result=task.await.expect("refresh worker");
        if conflict {
            assert_eq!(result.expect_err("stale materialization"),"Settings changed; refresh before saving.");
            assert!(store.state.lock().await.profiles[&target.profile_id].pending.contains("notifications.enabled"));
            assert!(!target.agent_dir.join("config.yml").exists(),"stale desired value never written");
            // The existing periodic refresh can retry the retained pending work.
            store.set_active_environment(&target.profile_id).await;
            store.reconcile(&target).await.expect("retry retained desired state");
        } else {result.expect("uncontended refresh");}
    }
}

#[tokio::test]
async fn native_settings_lock_apply_external_generation_and_credentials_once() {
    let (_dir,store,target,launcher)=fixture();
    launcher.credentials.store(true,Ordering::SeqCst);
    let snapshot=store.reconcile(&target).await.expect("credential metadata");
    let credential=||NativeSettingChange::Set {key:"auth.broker.token".into(),value:json!("synthetic-secret")};
    let mixed=store.apply(&target,NativeSettingScope::Machine,vec![credential(),NativeSettingChange::Set {key:"notifications.enabled".into(),value:json!(false)}],&snapshot.revision).await.expect_err("mixed persistence forbidden");
    assert!(mixed.starts_with("Save credentials separately"));
    assert!(!target.agent_dir.join("writes").exists());
    launcher.hold_launch.store(launcher.launches.load(Ordering::SeqCst)+2,Ordering::SeqCst);
    let task=tokio::spawn({let store=store.clone();let target=target.clone();let changes=vec![credential()];async move {store.apply(&target,NativeSettingScope::Machine,changes,&snapshot.revision).await}});
    wait_for_slow_native(&launcher).await;
    prompt_settings_reads(&store,&target,"after credential validation").await;
    std::fs::write(target.agent_dir.join("config.yaml"),b"{}").expect("external native generation");
    launcher.release.notify_one();
    assert_eq!(task.await.expect("credential worker").expect_err("external drift"),"Native configuration changed outside Noli; refresh before saving.");
    assert!(!target.agent_dir.join("writes").exists());
    let snapshot=store.reconcile(&target).await.expect("refresh external generation");
    let saved=store.apply(&target,NativeSettingScope::Machine,vec![credential()],&snapshot.revision).await.expect("separate credential write");
    store.reconcile(&target).await.expect("repeat refresh never writes credential again");
    assert_eq!(std::fs::read_to_string(target.agent_dir.join("writes")).expect("write receipt"),"write\n");
    assert!(!std::fs::read_to_string(&store.path).expect("durable desired state").contains("synthetic-secret"));
    assert!(saved.settings.iter().find(|setting|setting.key=="auth.broker.token").expect("credential setting").saved.is_none());
}

#[tokio::test]
async fn native_settings_lock_unchanged_pair_reconciliation_does_not_publish() {
    let (_dir,store,_target,_launcher)=fixture();
    let paired=BTreeSet::new();
    let controllers=std::collections::BTreeMap::new();
    store.gateway_reconcile_pairs(&paired,&controllers,store.gateway_pairing_epoch().await).await.expect("initialize independent membership");
    let before=noli_platform::fs::Stamp::of_path(&store.path,true).expect("durable metadata");
    let epoch=store.state.lock().await.epoch;
    store.persist_fault.store(1,Ordering::SeqCst);
    store.gateway_reconcile_pairs(&paired,&controllers,store.gateway_pairing_epoch().await).await.expect("unchanged pairing never persists");
    assert_eq!(store.persist_fault.load(Ordering::SeqCst),1);
    assert_eq!(store.state.lock().await.epoch,epoch);
    let after=noli_platform::fs::Stamp::of_path(&store.path,true).expect("metadata after no-op");
    assert_eq!((before.id,before.modified),(after.id,after.modified));
}

#[tokio::test]
async fn native_settings_lock_credential_write_conflict_never_replays_secret() {
    let (_dir,store,target,launcher)=fixture();
    launcher.credentials.store(true,Ordering::SeqCst);
    let snapshot=store.reconcile(&target).await.expect("initial credentials cache");
    launcher.hold_launch.store(launcher.launches.load(Ordering::SeqCst)+3,Ordering::SeqCst);
    let task=tokio::spawn({let store=store.clone();let target=target.clone();async move {
        store.apply(&target,NativeSettingScope::Machine,vec![NativeSettingChange::Set {key:"auth.broker.token".into(),value:json!("synthetic-write-once")}],&snapshot.revision).await
    }});
    wait_for_slow_native(&launcher).await;
    prompt_settings_reads(&store,&target,"after credential write admission").await;
    store.set_active_environment("other").await;
    launcher.release.notify_one();
    assert_eq!(task.await.expect("credential worker").expect_err("write epoch conflict"),"Settings changed; refresh before saving.");
    store.reconcile(&target).await.expect("recover authoritative native credential metadata");
    assert_eq!(std::fs::read_to_string(target.agent_dir.join("writes")).expect("native write receipts"),"write\n");
    assert!(!std::fs::read_to_string(&store.path).expect("desired state").contains("synthetic-write-once"));
}

#[test]
fn background_retry_backoff_doubles_to_an_hour() {
    use std::time::Duration;
    assert_eq!(super::retry_delay(1), Duration::from_secs(10));
    assert_eq!(super::retry_delay(2), Duration::from_secs(20));
    assert_eq!(super::retry_delay(5), Duration::from_secs(160));
    assert_eq!(super::retry_delay(12), Duration::from_secs(3600));
    assert_eq!(super::retry_delay(u32::MAX), Duration::from_secs(3600));
}

#[tokio::test]
async fn attempt_failures_are_recorded_only_against_the_attempted_intent() {
    let (_dir, store, target, _launcher) = fixture();
    let initial = store.reconcile(&target).await.expect("initial");
    let change = |value: bool| vec![NativeSettingChange::Set { key: "notifications.enabled".into(), value: json!(value) }];
    let accepted = store.apply_accepted(&target, NativeSettingScope::Machine, change(false), &initial.revision).await.expect("accepted without SDK");
    let SettingsRefresh::Discover(ticket) = store.prepare_refresh(&target, false).await.expect("prepare") else { panic!("pending discovers") };
    let superseded = ticket.attempt();
    store.apply_accepted(&target, NativeSettingScope::Machine, change(true), &accepted.revision).await.expect("replacement");
    store.record_failure(&superseded, "Native validation or persistence failed; no submitted values are included in diagnostics.").await.expect("record");
    assert!(store.status().await.application_errors.is_empty(), "a superseded attempt's failure is not recorded on the newer intent");
    store.record_failure(&superseded, "Settings changed; refresh before saving.").await.expect("record");
    let SettingsRefresh::Discover(ticket) = store.prepare_refresh(&target, false).await.expect("prepare") else { panic!("pending discovers") };
    store.record_failure(&ticket.attempt(), "Settings changed; refresh before saving.").await.expect("record");
    assert!(store.status().await.application_errors.is_empty(), "races with newer changes are left to their own refresh");
    store.record_failure(&ticket.attempt(), "Native validation or persistence failed; no submitted values are included in diagnostics.").await.expect("record");
    assert!(store.status().await.application_errors.contains_key(&format!("{}:notifications.enabled", target.profile_id)));
}

/// Incoming controller grants reported by the Mesh helper.
fn controllers(entries: &[(&str, &str)]) -> std::collections::BTreeMap<String, MeshGrant> {
    entries
        .iter()
        .map(|(id, generation)| {
            (
                (*id).to_owned(),
                MeshGrant {
                    generation: (*generation).to_owned(),
                },
            )
        })
        .collect()
}

async fn authorized(store: &NativeSettingsStore, peer: &str) -> Option<bool> {
    store.gateway_membership_status().await.peers.into_iter().find(|status| status.instance_id == peer).map(|status| status.authorized)
}

/// A fresh installation admits no incoming controller without a host decision.
#[tokio::test]
async fn gateway_replica_fresh_state_admits_only_outgoing_servers() {
    let dir = tempfile::tempdir().expect("temporary directory");
    let store = NativeSettingsStore::open(dir.path(), "fresh-host".into()).expect("private state");
    let phone = NativeSyncState::new("phone-instance".into()).expect("phone identity");
    let replicas = store.gateway_reconcile_pairs(&BTreeSet::from(["server".to_owned()]), &controllers(&[("phone", "g1")]), store.gateway_pairing_epoch().await).await.expect("reconcile");
    assert_eq!(replicas, BTreeSet::from(["server".to_owned()]));
    assert!(store.gateway_admit_pair("phone".into(), phone.identity().expect("identity"), "gateway.paired.v1".into(), "Phone".into(), Some("g1")).await.is_err());
    drop(store);
    let store = NativeSettingsStore::open(dir.path(), "fresh-host".into()).expect("reopened");
    assert!(
        store.gateway_replica_approvals().await.is_empty(),
        "reopening does not approve incoming controllers"
    );
    assert!(
        store
            .gateway_replica_decide("phone", Some(String::new()))
            .await
            .is_err(),
        "a decision must bind a grant generation"
    );
}

#[tokio::test]
async fn gateway_pairing_snapshot_rejects_stale_host_decisions() {
    let dir = tempfile::tempdir().expect("temporary directory");
    let store = NativeSettingsStore::open(dir.path(), "host".into()).expect("private state");
    // Mesh status was read before the host approved the new controller.
    let epoch = store.gateway_pairing_epoch().await;
    let old_controllers = controllers(&[]);
    store.gateway_replica_decide("desktop", Some("g1".into())).await.expect("approve incoming replica");
    let desktop = NativeSyncState::new("desktop-instance".into()).expect("peer identity");
    store.gateway_admit_pair("desktop".into(), desktop.identity().expect("identity"), "gateway.paired.v1".into(), "Desktop".into(), Some("g1")).await.expect("admit approved peer");
    assert_eq!(authorized(&store, "desktop").await, Some(true));
    let result = store.gateway_reconcile_pairs(&BTreeSet::new(), &old_controllers, epoch).await;
    assert!(result.is_err(), "an older Mesh observation cannot revoke a newer host decision");
    assert_eq!(store.gateway_replica_approvals().await["desktop"].generation, "g1");
    assert_eq!(authorized(&store, "desktop").await, Some(true));

    let current = controllers(&[("desktop", "g1")]);
    let epoch = store.gateway_pairing_epoch().await;
    // Unrelated native authorization changes must not tear down Gateway watches.
    let native = NativeSyncState::new("native-only-instance".into()).expect("native identity");
    store.authorize("native-only".into(), native.identity().expect("identity"), "native-only-group".into(), "Native only".into(), true).await.expect("independent native authorization");
    assert_eq!(store.gateway_reconcile_pairs(&BTreeSet::new(), &current, epoch).await.expect("fresh pairing"), BTreeSet::from(["desktop".to_owned()]));
    let epoch = store.gateway_pairing_epoch().await;
    store.gateway_replica_decide("desktop", None).await.expect("withdraw approval");
    assert!(store.gateway_reconcile_pairs(&BTreeSet::new(), &current, epoch).await.is_err(), "an older observation cannot restore a withdrawn decision");
    assert!(store.gateway_replica_approvals().await.is_empty());
    assert!(store.gateway_admit_pair("desktop".into(), desktop.identity().expect("identity"), "gateway.paired.v1".into(), "Desktop".into(), Some("g1")).await.is_err());
    assert!(store.gateway_reconcile_pairs(&BTreeSet::new(), &current, store.gateway_pairing_epoch().await).await.expect("fresh withdrawal").is_empty());
    assert_eq!(authorized(&store, "desktop").await, Some(false));
}

#[tokio::test]
async fn gateway_pairing_snapshot_preserves_decision_fence_after_directory_sync_failure() {
    let dir = tempfile::tempdir().expect("temporary directory");
    let store = NativeSettingsStore::open(dir.path(), "host".into()).expect("private state");
    let epoch = store.gateway_pairing_epoch().await;
    store.persist_fault.store(2, Ordering::SeqCst);
    assert!(store.gateway_replica_decide("desktop", Some("g1".into())).await.is_err());
    assert!(store.gateway_reconcile_pairs(&BTreeSet::new(), &controllers(&[]), epoch).await.is_err(), "recovering a committed approval must retain its observation fence");
    assert_eq!(store.gateway_replica_approvals().await["desktop"].generation, "g1");
}

#[tokio::test]
async fn omp_consent_answers_recover_persisted_drift_locally_without_noop_work() {
    for answer in ["granted", "denied"] {
        let (dir, store, target, launcher) = fixture();
        let config = target.agent_dir.join("config.yml");
        std::fs::write(&config, json!({(CONSENT_KEY):"unset"}).to_string()).expect("initial consent");
        store.reconcile(&target).await.expect("materialized baseline");
        {
            let mut state = store.state.lock().await;
            let mut next = state.clone();
            let p = next.profiles.get_mut(&target.profile_id).expect("profile");
            p.pending.insert(CONSENT_KEY.into());
            p.errors.insert(CONSENT_KEY.into(), DRIFT_ERROR.into());
            next.revision = revision();
            store.publish(&mut state, next).expect("persist legacy drift");
        }
        std::fs::write(&config, json!({(CONSENT_KEY):answer}).to_string()).expect("OMP answer");
        drop(store);
        let store = NativeSettingsStore::open(dir.path(), "refresh-test".into()).expect("restart");
        let snapshot = store.reconcile(&target).await.expect("recover native answer");
        let setting = snapshot.settings.iter().find(|setting| setting.key == CONSENT_KEY).expect("consent");
        assert_eq!(setting.value, Some(json!(answer)));
        assert_eq!(setting.machine, Some(json!(answer)));
        assert_eq!(setting.status, "adopted");
        assert!(setting.error.is_none());
        assert!(snapshot.sync.pending_profiles.is_empty());
        assert!(store.session_blockers(&target.profile_id).await.is_empty());
        assert!(store.state.lock().await.sync.keys(&target.profile_id).is_empty(), "native answers are never broadcast");
        assert!(!target.agent_dir.join("writes").exists(), "adoption never writes OMP configuration");
        let stamp = Stamp::of_path(&store.path, true).expect("state stamp");
        let launches = launcher.launches.load(Ordering::SeqCst);
        for _ in 0..3 { assert_eq!(store.reconcile(&target).await.expect("cached").revision, snapshot.revision); }
        assert_eq!(launcher.launches.load(Ordering::SeqCst), launches);
        let observation = observed(&store, &target).await;
        assert_eq!(store.commit_refresh(&target, observation).await.expect("unchanged discovery").revision, snapshot.revision);
        let after = Stamp::of_path(&store.path, true).expect("unchanged state stamp");
        assert_eq!((stamp.id, stamp.modified), (after.id, after.modified));
    }
}

#[tokio::test]
async fn benign_drift_is_visible_but_failed_or_unfinished_saves_still_block() {
    let (_dir, store, target, launcher) = fixture();
    let config = target.agent_dir.join("config.yml");
    std::fs::write(&config, json!({"notifications.enabled":true}).to_string()).expect("baseline");
    store.reconcile(&target).await.expect("initial");
    {
        let mut state = store.state.lock().await;
        let profile = state.profiles.get_mut(&target.profile_id).expect("profile");
        profile.pending.insert("notifications.enabled".into());
        profile.errors.insert("notifications.enabled".into(), "Earlier native validator failure".into());
    }
    let before_discovery = launcher.launches.load(Ordering::SeqCst);
    std::fs::write(&config, json!({"notifications.enabled":false}).to_string()).expect("external drift");
    let snapshot = store.reconcile(&target).await.expect("observe drift");
    assert_eq!(launcher.launches.load(Ordering::SeqCst), before_discovery + 1, "observed drift needs discovery, not a redundant validator");
    assert_eq!(snapshot.settings[0].status, "drift");
    assert_eq!(snapshot.settings[0].value, Some(json!(false)));
    assert_eq!(snapshot.settings[0].machine, Some(json!(true)));
    assert!(snapshot.settings[0].error.is_some());
    assert!(snapshot.sync.pending_profiles.contains(&target.profile_id));
    assert!(store.session_blockers(&target.profile_id).await.is_empty());
    assert!(!target.agent_dir.join("writes").exists());
    store.record_refresh(&target, false, "fixture").await;
    let launches = launcher.launches.load(Ordering::SeqCst);
    let stamp = Stamp::of_path(&store.path, true).expect("state stamp");
    for _ in 0..3 {
        assert!(matches!(store.prepare_refresh_mode(&target, RefreshMode::Background, false, "fixture").await.expect("idle backoff"), SettingsRefresh::Unchanged));
    }
    assert_eq!(launcher.launches.load(Ordering::SeqCst), launches);
    let after = Stamp::of_path(&store.path, true).expect("unchanged state stamp");
    assert_eq!((stamp.id, stamp.modified), (after.id, after.modified));

    let accepted = store.apply_accepted(&target, NativeSettingScope::Machine, vec![NativeSettingChange::Set { key:"notifications.enabled".into(), value:json!(true) }], &snapshot.revision).await.expect("explicit replacement accepted");
    assert_eq!(store.session_blockers(&target.profile_id).await, ["notifications.enabled"]);
    launcher.fail_write.store(true, Ordering::SeqCst);
    let failed = store.reconcile(&target).await.expect("write failure reported");
    assert_ne!(failed.settings[0].error.as_deref(), Some(DRIFT_ERROR));
    assert_eq!(store.session_blockers(&target.profile_id).await, ["notifications.enabled"]);
    assert_ne!(failed.revision, accepted.revision);
    launcher.fail_write.store(false, Ordering::SeqCst);
    store.reconcile(&target).await.expect("retry");
    assert!(store.session_blockers(&target.profile_id).await.is_empty());
}

#[tokio::test]
async fn safety_drift_and_missing_cached_classification_fail_closed() {
    for (key, before, after) in [
        (CONSENT_KEY, json!("unset"), json!("unexpected")),
        ("tools.approvalMode", json!("never"), json!("always")),
        ("disabledExtensions", json!([]), json!(["plugin:omp-noli"])),
        ("hooks", json!({}), json!({"command":"run-untrusted"})),
        ("modelRoles", json!({}), json!({"default":"other/model"})),
        ("shellPath", json!("/bin/sh"), json!("/untrusted/shell")),
    ] {
        let (_dir, store, target, _launcher) = fixture();
        let config = target.agent_dir.join("config.yml");
        std::fs::write(&config, json!({(key):before}).to_string()).expect("safety baseline");
        store.reconcile(&target).await.expect("initial");
        store.state.lock().await.profiles.get_mut(&target.profile_id).expect("profile").pending.insert(key.into());
        std::fs::write(&config, json!({(key):after}).to_string()).expect("safety drift");
        store.reconcile(&target).await.expect("observed safety drift");
        assert_eq!(store.session_blockers(&target.profile_id).await, [key], "unsafe key {key}");
        assert!(!target.agent_dir.join("writes").exists());
    }
    let (_dir, store, target, _launcher) = fixture();
    std::fs::write(target.agent_dir.join("config.yml"), json!({"notifications.enabled":true}).to_string()).expect("baseline");
    store.reconcile(&target).await.expect("initial");
    store.state.lock().await.profiles.get_mut(&target.profile_id).expect("profile").pending.insert("notifications.enabled".into());
    std::fs::write(target.agent_dir.join("config.yml"), json!({"notifications.enabled":false}).to_string()).expect("drift");
    store.reconcile(&target).await.expect("observe");
    assert!(store.session_blockers(&target.profile_id).await.is_empty());
    store.metadata.lock().expect("metadata").clear();
    assert_eq!(store.session_blockers(&target.profile_id).await, ["notifications.enabled"]);
}

#[tokio::test]
async fn explicit_consent_save_wins_over_native_answer_across_retries_and_restart() {
    let (dir, store, target, _launcher) = fixture();
    let config = target.agent_dir.join("config.yml");
    std::fs::write(&config, json!({(CONSENT_KEY):"unset"}).to_string()).expect("baseline");
    let initial = store.reconcile(&target).await.expect("initial");
    store.apply_accepted(&target, NativeSettingScope::Machine, vec![NativeSettingChange::Set { key:CONSENT_KEY.into(), value:json!("denied") }], &initial.revision).await.expect("newer explicit save");
    std::fs::write(&config, json!({(CONSENT_KEY):"granted"}).to_string()).expect("native answer races accepted save");
    for _ in 0..2 {
        let snapshot = store.reconcile(&target).await.expect("retry preserves explicit desired state");
        let setting = snapshot.settings.iter().find(|setting| setting.key == CONSENT_KEY).expect("consent");
        assert_eq!(setting.machine, Some(json!("denied")));
        assert_ne!(setting.status, "adopted");
        assert_eq!(store.session_blockers(&target.profile_id).await, [CONSENT_KEY]);
    }
    drop(store);
    let store = NativeSettingsStore::open(dir.path(), "refresh-test".into()).expect("restart");
    let snapshot = store.reconcile(&target).await.expect("recover explicit save");
    assert_eq!(snapshot.settings.iter().find(|setting| setting.key == CONSENT_KEY).expect("consent").machine, Some(json!("denied")));
    assert_eq!(store.session_blockers(&target.profile_id).await, [CONSENT_KEY]);
    let snapshot = store.apply(&target, NativeSettingScope::Machine, vec![NativeSettingChange::Set { key:CONSENT_KEY.into(), value:json!("denied") }], &snapshot.revision).await.expect("explicit replacement resolves drift");
    assert_eq!(snapshot.settings.iter().find(|setting| setting.key == CONSENT_KEY).expect("consent").saved, Some(json!("denied")));
    assert!(store.session_blockers(&target.profile_id).await.is_empty());
}

#[test]
fn elided_native_ask_is_local_and_nested_authority_never_gets_a_drift_exemption() {
    let (_dir, _store, target, _launcher) = fixture();
    let mut consent = NativeDefinition {
        key:CONSENT_KEY.into(), label:String::new(), description:String::new(), value_type:"enum".into(),
        choices:vec![json!("unset"), json!("granted"), json!("denied")], default:Some(json!("unset")),
        effective:Some(json!("unset")), saved:None, provenance:"default".into(), credential:false, protocol_default:vec![],
    };
    let mut profile = ProfileState::default();
    profile.machine.insert(CONSENT_KEY.into(), DesiredValue::Set(json!("granted")));
    profile.materialized.insert(CONSENT_KEY.into(), Some(json!("granted")));
    observe_local(&target, &mut profile, std::slice::from_ref(&consent));
    assert_eq!(profile.machine[CONSENT_KEY], DesiredValue::Default);
    assert!(profile.adopted_consent);
    assert!(profile.pending.is_empty() && profile.errors.is_empty());
    consent.key = "temperature".into();
    consent.default = Some(json!(0.7));
    consent.saved = Some(json!(0.3));
    consent.effective = consent.saved.clone();
    consent.choices.clear();
    assert!(benign_drift(&BTreeMap::new(), &consent, [None, None]), "sampling is not a routing/authority gate");
    consent.key = "nativeOptions".into();
    for unsafe_value in [json!({"approvalMode":"never"}), json!({"command":"run-untrusted"}), json!({"apiToken":"private"})] {
        consent.saved = Some(unsafe_value);
        assert!(!benign_drift(&BTreeMap::new(), &consent, [None, None]));
    }
}

#[tokio::test]
async fn native_owned_skill_writes_never_become_pending_launch_work() {
    let (_dir, store, target, launcher) = fixture();
    let config = target.agent_dir.join("config.yml");
    std::fs::write(&config, json!({"disabledExtensions":[], "skills.customDirectories":["old-bundled-generation"]}).to_string()).expect("native baseline");
    store.reconcile(&target).await.expect("materialized baseline");
    let changed = json!({"disabledExtensions":["skill:custom"], "skills.customDirectories":["new-bundled-generation"]}).to_string();
    std::fs::write(&config, &changed).expect("Noli skill toggle and generation preparation");
    let before = launcher.launches.load(Ordering::SeqCst);
    let snapshot = store.reconcile(&target).await.expect("observe native-owned writes");
    assert_eq!(launcher.launches.load(Ordering::SeqCst), before + 1, "no validation of a native-owned write");
    assert!(snapshot.sync.pending_profiles.is_empty());
    assert!(snapshot.sync.application_errors.is_empty());
    assert!(store.session_blockers(&target.profile_id).await.is_empty());
    assert_eq!(snapshot.settings.iter().find(|setting| setting.key == "disabledExtensions").expect("skill controls").status, "drift");
    assert_eq!(std::fs::read_to_string(&config).expect("preserved native file"), changed);
    let stamp = Stamp::of_path(&store.path, true).expect("state stamp");
    for _ in 0..3 { store.reconcile(&target).await.expect("cached native state"); }
    assert_eq!(launcher.launches.load(Ordering::SeqCst), before + 1, "idle native drift does not spawn SDK children");
    let after = Stamp::of_path(&store.path, true).expect("unchanged state stamp");
    assert_eq!((stamp.id, stamp.modified), (after.id, after.modified));
}
