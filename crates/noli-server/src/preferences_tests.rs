//! Consumer-visible durability and causal preference invariants; no SDK process.
use super::NativeSettingsStore;
use crate::noli_preferences::{encode_key, PROFILE};
use crate::native_sync::{DesiredValue, NativeSyncState};
use noli_core::{CommandId, Core, DecidedEvent, ServerSettings};
use noli_ui_api::{PreferenceChange as Change, PreferenceEdit, PreferenceKey as Key, PreferenceScope as Scope, PreferenceSource as Source, PreferenceValue as Val, PreferencesApply};
use serde_json::json;

async fn apply(store: &NativeSettingsStore, scope: Scope, key: Key, change: Change) {
    let expected = store.preferences_snapshot().await.unwrap().revision;
    store.preferences_apply(PreferencesApply { expected, scope, edits: vec![PreferenceEdit { key, change }] }).await.unwrap();
}

async fn pair(a: &NativeSettingsStore, b: &NativeSettingsStore) {
    a.authorize("mesh-b".into(), b.identity().await.unwrap(), "fleet".into(), "B".into(), true).await.unwrap();
    b.authorize("mesh-a".into(), a.identity().await.unwrap(), "fleet".into(), "A".into(), true).await.unwrap();
}

/// Mesh pairing only: Gateway membership, never a settings-sync grant.
async fn pair_gateway(a: &NativeSettingsStore, b: &NativeSettingsStore) {
    a.gateway_admit_pair("mesh-b".into(), b.identity().await.unwrap(), "gateway.paired.v1".into(), "B".into(), None).await.unwrap();
    b.gateway_admit_pair("mesh-a".into(), a.identity().await.unwrap(), "gateway.paired.v1".into(), "A".into(), None).await.unwrap();
}

/// Writes an icon operation the way builds before pairing-based icons did.
async fn legacy_icon(store: &NativeSettingsStore, key: &Key, desired: DesiredValue) {
    let _writer = store.writer().await;
    let guard = store.state.clone().lock_owned().await;
    let mut next = guard.clone();
    next.sync.append(PROFILE, &encode_key(key).unwrap(), desired).unwrap();
    drop(store.publish_async(guard, next).await.unwrap());
}

#[tokio::test]
async fn migration_imports_only_persisted_fields_and_never_machine_paths() {
    let dir = tempfile::tempdir().unwrap();
    let store = NativeSettingsStore::open(dir.path(), "a".into()).unwrap();
    store.preferences_migrate(Some(&json!({
        "auto_settle_on_merge": false,
        "project_base_dir": "/private/projects",
        "storage_cleanup": {"worktree_on_delete": true, "logs_after_days": 30},
        "omp": {"secret": "never-replicate"}
    }))).await.unwrap();
    let view = store.preferences_snapshot().await.unwrap();
    assert!(view.entries.iter().find(|entry| entry.key == Key::AutoSettleOnMerge).unwrap().local.is_some());
    assert!(view.entries.iter().find(|entry| entry.key == Key::DefaultWorkspace).unwrap().local.is_none());
    assert!(view.entries.iter().find(|entry| entry.key == Key::WorktreeOnDelete).unwrap().local.is_some());
    let serialized = serde_json::to_string(&*store.state.lock().await).unwrap();
    assert!(!serialized.contains("/private/projects"));
    assert!(!serialized.contains("never-replicate"));
    drop(store);
    let store = NativeSettingsStore::open(dir.path(), "a".into()).unwrap();
    store.preferences_migrate(Some(&json!({"default_workspace": "checkout"}))).await.unwrap();
    assert_eq!(view, store.preferences_snapshot().await.unwrap());
}

#[tokio::test]
async fn local_default_is_not_inheritance_and_unrelated_core_fields_survive() {
    let dir_a = tempfile::tempdir().unwrap();
    let dir_b = tempfile::tempdir().unwrap();
    let a = NativeSettingsStore::open(dir_a.path(), "a".into()).unwrap();
    let b = NativeSettingsStore::open(dir_b.path(), "b".into()).unwrap();
    a.preferences_migrate(None).await.unwrap();
    b.preferences_migrate(None).await.unwrap();
    pair(&a, &b).await;
    apply(&a, Scope::Fleet, Key::AutoSettleOnMerge, Change::Set(Val::AutoSettleOnMerge(false))).await;
    let core = Core::open_in_memory().unwrap();
    let mut settings = ServerSettings::default();
    settings.project_base_dir = Some("/local/path".into());
    settings.storage_cleanup.logs_after_days = Some(30);
    core.apply(None, &CommandId::generate(), vec![DecidedEvent::SettingsChanged { settings }], vec![]).unwrap();
    apply(&a, Scope::ThisMachine, Key::AutoSettleOnMerge, Change::Default).await;
    a.preferences_project(&core).await.unwrap();
    assert!(core.settings().unwrap().0.auto_settle_on_merge);
    apply(&a, Scope::ThisMachine, Key::AutoSettleOnMerge, Change::Inherit).await;
    a.preferences_project(&core).await.unwrap();
    let settings = core.settings().unwrap().0;
    assert!(!settings.auto_settle_on_merge);
    assert_eq!(settings.project_base_dir.as_deref(), Some("/local/path"));
    assert_eq!(settings.storage_cleanup.logs_after_days, Some(30));
    apply(&a, Scope::Fleet, Key::AutoSettleOnMerge, Change::Inherit).await;
    a.preferences_project(&core).await.unwrap();
    assert!(core.settings().unwrap().0.auto_settle_on_merge);
    assert!(a.state.lock().await.sync.operations.values().all(|op| op.desired != DesiredValue::Inherit));
}

#[tokio::test]
async fn unequal_concurrent_heads_fall_back_until_explicit_resolution() {
    let dir_a = tempfile::tempdir().unwrap();
    let dir_b = tempfile::tempdir().unwrap();
    let a = NativeSettingsStore::open(dir_a.path(), "a".into()).unwrap();
    let b = NativeSettingsStore::open(dir_b.path(), "b".into()).unwrap();
    a.preferences_migrate(None).await.unwrap();
    b.preferences_migrate(None).await.unwrap();
    pair(&a, &b).await;
    apply(&a, Scope::Fleet, Key::RefreshIntervalSecs, Change::Set(Val::RefreshIntervalSecs(120))).await;
    apply(&b, Scope::Fleet, Key::RefreshIntervalSecs, Change::Set(Val::RefreshIntervalSecs(300))).await;
    let envelope_a = a.encode_for("mesh-b").await.unwrap();
    let envelope_b = b.encode_for("mesh-a").await.unwrap();
    a.merge_from("mesh-b", envelope_b).await.unwrap();
    b.merge_from("mesh-a", envelope_a).await.unwrap();
    for store in [&a, &b] {
        let view = store.preferences_snapshot().await.unwrap();
        let field = view.entries.iter().find(|entry| entry.key == Key::RefreshIntervalSecs).unwrap();
        assert!(field.conflict);
        assert_eq!(field.source, Source::Conflict);
        assert_eq!(field.effective, Val::RefreshIntervalSecs(60));
        assert_eq!(field.candidates.len(), 2);
    }
    apply(&a, Scope::ThisMachine, Key::RefreshIntervalSecs, Change::Set(Val::RefreshIntervalSecs(900))).await;
    let view = a.preferences_snapshot().await.unwrap();
    let field = view.entries.iter().find(|entry| entry.key == Key::RefreshIntervalSecs).unwrap();
    assert!(field.conflict);
    assert_eq!(field.effective, Val::RefreshIntervalSecs(900));
    apply(&a, Scope::Fleet, Key::RefreshIntervalSecs, Change::Set(Val::RefreshIntervalSecs(300))).await;
    b.merge_from("mesh-a", a.encode_for("mesh-b").await.unwrap()).await.unwrap();
    let view = b.preferences_snapshot().await.unwrap();
    let field = view.entries.iter().find(|entry| entry.key == Key::RefreshIntervalSecs).unwrap();
    assert!(!field.conflict);
    assert_eq!(field.effective, Val::RefreshIntervalSecs(300));
}

#[tokio::test]
async fn equal_concurrent_heads_and_duplicate_deliveries_do_not_republish() {
    let dir_a = tempfile::tempdir().unwrap();
    let dir_b = tempfile::tempdir().unwrap();
    let a = NativeSettingsStore::open(dir_a.path(), "a".into()).unwrap();
    let b = NativeSettingsStore::open(dir_b.path(), "b".into()).unwrap();
    a.preferences_migrate(None).await.unwrap();
    b.preferences_migrate(None).await.unwrap();
    pair(&a, &b).await;
    for store in [&a, &b] { apply(store, Scope::Fleet, Key::TaskDismissal, Change::Set(Val::TaskDismissal(300))).await; }
    let envelope = b.encode_for("mesh-a").await.unwrap();
    a.merge_from("mesh-b", envelope.clone()).await.unwrap();
    let view = a.preferences_snapshot().await.unwrap();
    let field = view.entries.iter().find(|entry| entry.key == Key::TaskDismissal).unwrap();
    assert!(!field.conflict);
    assert_eq!(field.candidates.len(), 2);
    assert!(view.sync.conflicts.is_empty());
    let core = Core::open_in_memory().unwrap();
    a.preferences_project(&core).await.unwrap();
    let revision = core.settings().unwrap().1;
    let mut watcher = a.replication_revision();
    watcher.borrow_and_update();
    assert!(a.merge_from("mesh-b", envelope).await.unwrap().is_empty());
    assert!(!a.preferences_project(&core).await.unwrap());
    assert_eq!(revision, core.settings().unwrap().1);
    assert!(!watcher.has_changed().unwrap());
    a.mark_offline("mesh-b").await.unwrap();
    a.mark_error("mesh-b", "do not expose input").await.unwrap();
    a.mark_unsupported("mesh-b").await.unwrap();
    assert!(!watcher.has_changed().unwrap());
}

#[tokio::test]
async fn new_fleet_edits_preserve_known_offline_and_unsupported_delivery_state() {
    let dir_a = tempfile::tempdir().unwrap();
    let dir_b = tempfile::tempdir().unwrap();
    let a = NativeSettingsStore::open(dir_a.path(), "a".into()).unwrap();
    let b = NativeSettingsStore::open(dir_b.path(), "b".into()).unwrap();
    a.preferences_migrate(None).await.unwrap();
    b.preferences_migrate(None).await.unwrap();
    pair(&a, &b).await;
    for (status, seconds) in [("offline", 300), ("unsupported", 900), ("error", 120)] {
        match status {
            "offline" => a.mark_offline("mesh-b").await.unwrap(),
            "unsupported" => a.mark_unsupported("mesh-b").await.unwrap(),
            _ => a.mark_error("mesh-b", "private diagnostics").await.unwrap(),
        }
        let before = a.preferences_snapshot().await.unwrap().sync.peers.remove(0);
        apply(&a, Scope::Fleet, Key::RefreshIntervalSecs, Change::Set(Val::RefreshIntervalSecs(seconds))).await;
        let snapshot = a.preferences_snapshot().await.unwrap();
        assert_eq!(snapshot.sync.peers[0].status, status);
        assert_eq!(snapshot.sync.peers[0].error, before.error);
        assert_eq!(snapshot.entries.iter().find(|entry| entry.key == Key::RefreshIntervalSecs).unwrap().effective, Val::RefreshIntervalSecs(seconds));
    }
    b.merge_from("mesh-a", a.encode_for("mesh-b").await.unwrap()).await.unwrap();
    let core = Core::open_in_memory().unwrap();
    b.preferences_project(&core).await.unwrap();
    a.merge_from("mesh-b", b.encode_for("mesh-a").await.unwrap()).await.unwrap();
    let delivered = a.preferences_snapshot().await.unwrap();
    assert_eq!(delivered.sync.peers[0].status, "applied");
    assert!(delivered.sync.peers[0].error.is_none());
}

#[tokio::test]
async fn projection_restart_repairs_both_crash_boundaries_without_duplicate_events() {
    let dir = tempfile::tempdir().unwrap();
    let database = dir.path().join("core.db");
    let store = NativeSettingsStore::open(dir.path(), "a".into()).unwrap();
    let core = Core::open(&database).unwrap();
    store.preferences_migrate(None).await.unwrap();
    apply(&store, Scope::ThisMachine, Key::RefreshIntervalSecs, Change::Set(Val::RefreshIntervalSecs(300))).await;
    // Crash after desired persistence, before Core projection.
    drop(store);
    let store = NativeSettingsStore::open(dir.path(), "a".into()).unwrap();
    assert!(store.preferences_snapshot().await.unwrap().pending);
    assert!(store.preferences_project(&core).await.unwrap());
    assert_eq!(core.settings().unwrap().0.refresh_interval_secs, 300);
    apply(&store, Scope::ThisMachine, Key::RefreshIntervalSecs, Change::Set(Val::RefreshIntervalSecs(900))).await;
    // Core commits, then the acknowledgement fails before its atomic rename.
    store.persist_fault.store(1, std::sync::atomic::Ordering::SeqCst);
    assert!(store.preferences_project(&core).await.is_err());
    let revision = core.settings().unwrap().1;
    assert_eq!(core.settings().unwrap().0.refresh_interval_secs, 900);
    drop(store);
    drop(core);
    let store = NativeSettingsStore::open(dir.path(), "a".into()).unwrap();
    let core = Core::open(&database).unwrap();
    assert!(store.preferences_snapshot().await.unwrap().pending);
    assert!(!store.preferences_project(&core).await.unwrap());
    assert_eq!(revision, core.settings().unwrap().1);
    assert!(!store.preferences_snapshot().await.unwrap().pending);
    // An acknowledged desired revision still repairs a rebuilt Core at startup.
    let rebuilt = Core::open_in_memory().unwrap();
    store.preferences_initialize(&rebuilt, None).unwrap();
    assert_eq!(rebuilt.settings().unwrap().0.refresh_interval_secs, 900);
    let rebuilt_revision = rebuilt.settings().unwrap().1;
    store.preferences_initialize(&rebuilt, None).unwrap();
    assert_eq!(rebuilt.settings().unwrap().1, rebuilt_revision);
}

#[tokio::test]
async fn repository_keys_merge_independently_and_inherit_removes_last_local_selection() {
    let dir_a = tempfile::tempdir().unwrap();
    let dir_b = tempfile::tempdir().unwrap();
    let a = NativeSettingsStore::open(dir_a.path(), "a".into()).unwrap();
    let b = NativeSettingsStore::open(dir_b.path(), "b".into()).unwrap();
    a.preferences_migrate(None).await.unwrap();
    b.preferences_migrate(None).await.unwrap();
    pair(&a, &b).await;
    let first = Key::RemoteBranch { repository: "git.example:8443/team/nested/one".into() };
    let second = Key::RemoteBranch { repository: "git.example:8443/team/two".into() };
    apply(&a, Scope::Fleet, first.clone(), Change::Set(Val::RemoteBranch(Some("refs/remotes/origin/feature/one".into())))).await;
    apply(&b, Scope::Fleet, second.clone(), Change::Set(Val::RemoteBranch(Some("refs/remotes/upstream/main".into())))).await;
    a.merge_from("mesh-b", b.encode_for("mesh-a").await.unwrap()).await.unwrap();
    let core = Core::open_in_memory().unwrap();
    a.preferences_project(&core).await.unwrap();
    assert_eq!(core.settings().unwrap().0.remote_branch_preferences.len(), 2);
    apply(&a, Scope::Fleet, first, Change::Default).await;
    a.preferences_project(&core).await.unwrap();
    assert_eq!(core.settings().unwrap().0.remote_branch_preferences.len(), 1);
    let third = Key::RemoteBranch { repository: "git.example/local/three".into() };
    apply(&a, Scope::ThisMachine, third.clone(), Change::Set(Val::RemoteBranch(Some("refs/remotes/origin/local".into())))).await;
    a.preferences_project(&core).await.unwrap();
    assert_eq!(core.settings().unwrap().0.remote_branch_preferences.len(), 2);
    apply(&a, Scope::ThisMachine, third, Change::Inherit).await;
    a.preferences_project(&core).await.unwrap();
    assert_eq!(core.settings().unwrap().0.remote_branch_preferences.len(), 1);
    assert!(core.settings().unwrap().0.remote_branch_preferences.contains_key("git.example:8443/team/two"));
}

#[tokio::test]
async fn invalid_typed_changes_and_revoked_grants_cannot_mutate_state() {
    let dir = tempfile::tempdir().unwrap();
    let store = NativeSettingsStore::open(dir.path(), "a".into()).unwrap();
    store.preferences_migrate(None).await.unwrap();
    let mut peer = NativeSyncState::new("b".into()).unwrap();
    store.authorize("mesh-b".into(), peer.identity().unwrap(), "fleet".into(), "B".into(), true).await.unwrap();
    peer.authorize("mesh-a".into(), store.identity().await.unwrap(), "fleet".into(), "A".into(), true).unwrap();
    let expected = store.preferences_snapshot().await.unwrap().revision;
    for (key, value) in [
        (Key::RefreshIntervalSecs, Val::RefreshIntervalSecs(86_401)),
        (Key::RefreshIntervalSecs, Val::TaskDismissal(300)),
        (Key::AutoSettleAfterDays, Val::AutoSettleAfterDays(Some(0))),
        (Key::WorktreeAfterDays, Val::WorktreeAfterDays(Some(3651))),
        (Key::TaskDismissal, Val::TaskDismissal(31)),
        (Key::DefaultWorkspace, Val::DefaultWorkspace(noli_ui_api::WorkspaceKind::Temporary)),
    ] {
        let error = store.preferences_apply(PreferencesApply { expected: expected.clone(), scope: Scope::Fleet, edits: vec![PreferenceEdit { key, change: Change::Set(value) }] }).await.unwrap_err();
        assert!(matches!(error, crate::noli_preferences::PreferenceApplyError::Invalid(_)));
    }
    for repository in ["https://user:secret@example/repo", "C:/Users/me/repo", "/private/repo", "git.example/team/repo?token=private", "repo"] {
        assert!(encode_key(&Key::RemoteBranch { repository: repository.into() }).is_err());
    }
    assert!(peer.append(PROFILE, "project_base_dir", DesiredValue::Set(json!("/private"))).is_err());
    assert!(peer.append(PROFILE, "refresh_interval_secs", DesiredValue::Set(json!({"field":"refresh_interval_secs","value":86_401}))).is_err());
    peer.append(PROFILE, "refresh_interval_secs", DesiredValue::Set(json!({"field":"refresh_interval_secs","value":300}))).unwrap();
    let envelope = peer.encode_for("mesh-a").unwrap();
    let mut invalid = envelope.clone();
    let op = &mut invalid.operations[0];
    op.desired = DesiredValue::Set(json!({"field":"refresh_interval_secs","value":86_401}));
    let signed = serde_json::to_vec(&(&op.id, &op.group_id, &op.profile_id, &op.key, &op.desired, &op.context)).unwrap();
    use base64::Engine;
    use ed25519_dalek::Signer;
    op.signature = base64::engine::general_purpose::STANDARD.encode(peer.signer().unwrap().sign(&signed).to_bytes());
    assert!(store.merge_from("mesh-b", invalid).await.unwrap_err().contains("supported range"));
    let mut invalid = envelope.clone();
    let op = &mut invalid.operations[0];
    op.key = format!("remote_branch.{}", base64::engine::general_purpose::URL_SAFE_NO_PAD.encode("Git.Example/Team/Repo"));
    op.desired = DesiredValue::Default;
    assert!(peer.append(PROFILE, &op.key, DesiredValue::Default).unwrap_err().contains("normalized"));
    let signed = serde_json::to_vec(&(&op.id, &op.group_id, &op.profile_id, &op.key, &op.desired, &op.context)).unwrap();
    op.signature = base64::engine::general_purpose::STANDARD.encode(peer.signer().unwrap().sign(&signed).to_bytes());
    assert!(store.merge_from("mesh-b", invalid).await.unwrap_err().contains("normalized"));
    store.revoke("mesh-b").await.unwrap();
    assert!(store.merge_from("mesh-b", envelope).await.is_err());
    assert_eq!(expected, store.preferences_snapshot().await.unwrap().revision);
    assert!(store.state.lock().await.sync.operations.is_empty());
}

#[tokio::test]
async fn source_only_edits_notify_ui_without_replication_or_core_events() {
    let dir = tempfile::tempdir().unwrap();
    let store = NativeSettingsStore::open(dir.path(), "a".into()).unwrap();
    let core = Core::open_in_memory().unwrap();
    let initial_revision = core.settings().unwrap().1;
    store.preferences_migrate(None).await.unwrap();
    store.preferences_project(&core).await.unwrap();
    let core_revision = core.settings().unwrap().1;
    assert_eq!(initial_revision, core_revision);
    let before = store.preferences_snapshot().await.unwrap();
    let ui_updates = store.preference_updates();
    let replication = store.replication_revision();
    apply(&store, Scope::ThisMachine, Key::RefreshIntervalSecs, Change::Default).await;
    assert!(!store.preferences_project(&core).await.unwrap());
    assert!(ui_updates.has_changed().unwrap());
    assert!(!replication.has_changed().unwrap());
    assert_eq!(core_revision, core.settings().unwrap().1);
    let after = store.preferences_snapshot().await.unwrap();
    assert_ne!(before.revision, after.revision);
    assert_eq!(after.entries.iter().find(|entry| entry.key == Key::RefreshIntervalSecs).unwrap().source, Source::ThisMachine);
    assert!(store.preferences_apply(PreferencesApply {
        expected: before.revision,
        scope: Scope::ThisMachine,
        edits: vec![PreferenceEdit { key: Key::RefreshIntervalSecs, change: Change::Set(Val::RefreshIntervalSecs(300)) }],
    }).await.is_err());
    assert_eq!(after, store.preferences_snapshot().await.unwrap());
}

#[tokio::test]
async fn repository_migration_preserves_saved_rows_without_adopting_aliases() {
    let dir = tempfile::tempdir().unwrap();
    let database = dir.path().join("core.db");
    let mut store = NativeSettingsStore::open(dir.path(), "a".into()).unwrap();
    let mut core = Core::open(&database).unwrap();
    let mut repositories = serde_json::Map::new();
    let mut keys = Vec::new();
    for url in [
        "https://Git.Example:443/Team/Repo.git", "http://git.example:443/Team/Nested/Two.git",
        "https://git.example:80/Team/Three.git", "https://[::1]:8443/Team/Four.git",
        "https://git.example/team/five.git.git", "https://git.example/team/six.GIT",
    ] {
        let repository = noli_forge::parse_remote_url(url).unwrap().key();
        assert!(encode_key(&Key::RemoteBranch { repository: repository.clone() }).is_ok());
        repositories.insert(repository.clone(), json!({"reference":"refs/remotes/origin/kept", "selected_ms":1}));
        keys.push(repository);
    }
    for (repository, reference) in [
        ("Git.Example/Team/Repo", "refs/remotes/origin/alias-one"),
        ("git.example/TEAM/repo", "refs/remotes/origin/alias-two"),
        ("/private/repo", "refs/remotes/origin/stale"),
        ("git.example/invalid/repo", "not-a-remote-ref"),
    ] {
        repositories.insert(repository.into(), json!({"reference":reference, "selected_ms":999}));
    }
    let saved = json!({"refresh_interval_secs":300,"remote_branch_preferences":repositories});
    let mut settings = ServerSettings::default();
    settings.refresh_interval_secs = 300;
    settings.remote_branch_preferences = serde_json::from_value(saved["remote_branch_preferences"].clone()).unwrap();
    let original = settings.remote_branch_preferences.clone();
    core.apply(None, &CommandId::generate(), vec![DecidedEvent::SettingsChanged { settings }], vec![]).unwrap();
    store.preferences_initialize(&core, Some(&saved)).unwrap();
    let effective = core.settings().unwrap().0;
    assert_eq!(effective.refresh_interval_secs, 300);
    assert_eq!(effective.remote_branch_preferences, original);
    let before = store.preferences_snapshot().await.unwrap();
    let owned: Vec<_> = before.entries.iter().filter_map(|entry| match &entry.key {
        Key::RemoteBranch { repository } => Some(repository.clone()),
        _ => None,
    }).collect();
    assert_eq!(owned.len(), keys.len());
    assert!(keys.iter().all(|key| owned.contains(key)));
    let invalid = Key::RemoteBranch { repository: "Git.Example/Team/Repo".into() };
    assert!(store.preferences_apply(PreferencesApply { expected: before.revision.clone(), scope: Scope::ThisMachine, edits: vec![PreferenceEdit { key: invalid, change: Change::Set(Val::RemoteBranch(Some("refs/remotes/origin/rejected".into()))) }] }).await.is_err());
    assert_eq!(before, store.preferences_snapshot().await.unwrap());
    drop(store);
    drop(core);
    store = NativeSettingsStore::open(dir.path(), "a".into()).unwrap();
    core = Core::open(&database).unwrap();
    store.preferences_initialize(&core, None).unwrap();
    assert_eq!(before, store.preferences_snapshot().await.unwrap());
    assert_eq!(core.settings().unwrap().0.remote_branch_preferences, original);
    let key = Key::RemoteBranch { repository: keys[0].clone() };
    let mut cleared = original;
    cleared.remove(&keys[0]);
    for change in [Change::Default, Change::Set(Val::RemoteBranch(None)), Change::Inherit] {
        apply(&store, Scope::ThisMachine, key.clone(), Change::Set(Val::RemoteBranch(Some("refs/remotes/origin/selected".into())))).await;
        store.preferences_project(&core).await.unwrap();
        assert_eq!(core.settings().unwrap().0.remote_branch_preferences[&keys[0]].reference, "refs/remotes/origin/selected");
        apply(&store, Scope::ThisMachine, key.clone(), change).await;
        // Restart after the desired reset commits but before Core projection.
        drop(store);
        drop(core);
        store = NativeSettingsStore::open(dir.path(), "a".into()).unwrap();
        core = Core::open(&database).unwrap();
        store.preferences_initialize(&core, None).unwrap();
        assert_eq!(core.settings().unwrap().0.remote_branch_preferences, cleared);
        assert_eq!(store.preferences_snapshot().await.unwrap().entries.iter().find(|entry| entry.key == key).unwrap().effective, Val::RemoteBranch(None));
    }
}

#[tokio::test]
async fn local_durability_errors_notify_only_adopted_state_and_keep_replication_quiet() {
    let dir = tempfile::tempdir().unwrap();
    let store = NativeSettingsStore::open(dir.path(), "a".into()).unwrap();
    let core = Core::open_in_memory().unwrap();
    store.preferences_initialize(&core, None).unwrap();
    let mut updates = store.preference_updates();
    let replication = store.replication_revision();
    for change in [Change::Set(Val::RefreshIntervalSecs(300)), Change::Default, Change::Inherit] {
        updates.borrow_and_update();
        let before = store.preferences_snapshot().await.unwrap();
        let request = PreferencesApply { expected: before.revision.clone(), scope: Scope::ThisMachine, edits: vec![PreferenceEdit { key: Key::RefreshIntervalSecs, change }] };
        store.persist_fault.store(1, std::sync::atomic::Ordering::SeqCst);
        assert!(store.preferences_apply(request.clone()).await.is_err());
        assert_eq!(before, store.preferences_snapshot().await.unwrap());
        assert!(!updates.has_changed().unwrap());
        store.persist_fault.store(2, std::sync::atomic::Ordering::SeqCst);
        assert!(matches!(store.preferences_apply(request).await.unwrap_err(), crate::noli_preferences::PreferenceApplyError::Storage(message) if message.contains("durability")));
        let adopted = store.preferences_snapshot().await.unwrap();
        assert_ne!(before.revision, adopted.revision);
        assert!(updates.has_changed().unwrap());
        assert!(!replication.has_changed().unwrap());
        let reopened = NativeSettingsStore::open(dir.path(), "a".into()).unwrap();
        assert_eq!(adopted, reopened.preferences_snapshot().await.unwrap());
        store.preferences_project(&core).await.unwrap();
    }
    updates.borrow_and_update();
    let revision = core.settings().unwrap().1;
    apply(&store, Scope::ThisMachine, Key::RefreshIntervalSecs, Change::Inherit).await;
    assert!(!updates.has_changed().unwrap());
    assert!(!replication.has_changed().unwrap());
    assert!(!store.preferences_project(&core).await.unwrap());
    assert_eq!(revision, core.settings().unwrap().1);
}

#[tokio::test]
async fn saved_issue_filters_survive_restart_but_never_enter_fleet_operations() {
    use noli_ui_api::{ForgeIssueQuery, SavedForgeIssueFilter};
    let dir = tempfile::tempdir().unwrap();
    let store = NativeSettingsStore::open(dir.path(), "issue-reader".into()).unwrap();
    store.preferences_migrate(None).await.unwrap();
    let filters = vec![SavedForgeIssueFilter { name: "Assigned bugs".into(), query: ForgeIssueQuery::Github { qualifiers: "is:open assignee:@me label:bug".into() } }];
    apply(&store, Scope::ThisMachine, Key::IssueFilters, Change::Set(Val::IssueFilters(filters.clone()))).await;
    assert!(store.state.lock().await.sync.operations.values().all(|operation| operation.key != "issue_filters"));
    let expected = store.preferences_snapshot().await.unwrap().revision;
    assert!(store.preferences_apply(PreferencesApply { expected, scope: Scope::Fleet, edits: vec![PreferenceEdit { key: Key::IssueFilters, change: Change::Set(Val::IssueFilters(filters.clone())) }] }).await.is_err());
    assert!(crate::noli_preferences::validate_operation("issue_filters", &DesiredValue::Default).is_err());
    drop(store);
    let store = NativeSettingsStore::open(dir.path(), "issue-reader".into()).unwrap();
    let snapshot = store.preferences_snapshot().await.unwrap();
    let entry = snapshot.entries.iter().find(|entry| entry.key == Key::IssueFilters).unwrap();
    assert_eq!(entry.effective, Val::IssueFilters(filters));
    assert_eq!(entry.source, Source::ThisMachine);
    assert!(entry.fleet.is_none());
    let expected = snapshot.revision;
    let invalid = Val::IssueFilters(vec![SavedForgeIssueFilter { name: "".into(), query: ForgeIssueQuery::Github { qualifiers: "is:open".into() } }]);
    assert!(store.preferences_apply(PreferencesApply { expected, scope: Scope::ThisMachine, edits: vec![PreferenceEdit { key: Key::IssueFilters, change: Change::Set(invalid) }] }).await.is_err());
}

#[tokio::test]
async fn preference_save_persists_off_the_async_worker() {
    let dir = tempfile::tempdir().unwrap();
    let store = std::sync::Arc::new(NativeSettingsStore::open(dir.path(), "a".into()).unwrap());
    store.preferences_migrate(None).await.unwrap();
    let (release, hold) = std::sync::mpsc::channel();
    *store.persist_hold.lock() = Some(hold);
    let save = tokio::spawn({
        let store = store.clone();
        async move { apply(&store, Scope::ThisMachine, Key::RefreshIntervalSecs, Change::Set(Val::RefreshIntervalSecs(300))).await }
    });
    // This current-thread runtime has one worker. If the save's atomic replace
    // and fsync ran on it, the held persistence would stall this timer.
    let started = std::time::Instant::now();
    tokio::time::sleep(std::time::Duration::from_millis(20)).await;
    tokio::task::yield_now().await;
    assert!(started.elapsed() < std::time::Duration::from_secs(1), "preference save blocked the async worker");
    assert!(store.persist_hold.lock().is_none(), "the save reached persistence");
    release.send(()).unwrap();
    save.await.unwrap();
    assert_eq!(store.preferences_snapshot().await.unwrap().entries.iter().find(|entry| entry.key == Key::RefreshIntervalSecs).unwrap().effective, Val::RefreshIntervalSecs(300));
}

#[tokio::test]
async fn machine_icons_ride_pairing_exchange_clear_reopen_and_duplicate_without_crossing_identities() {
    use noli_ui_api::MachineIcon;
    let dir_a = tempfile::tempdir().unwrap();
    let dir_b = tempfile::tempdir().unwrap();
    let a = NativeSettingsStore::open(dir_a.path(), "a".into()).unwrap();
    let b = NativeSettingsStore::open(dir_b.path(), "b".into()).unwrap();
    a.preferences_migrate(None).await.unwrap();
    b.preferences_migrate(None).await.unwrap();
    let first = Key::MachineIcon { machine: "server-a-123".into() };
    let second = Key::MachineIcon { machine: "server-b-456".into() };
    // Unpaired machines keep icon choices local; the error names pairing, not settings sync.
    let unpaired = a.preferences_apply(PreferencesApply { expected: a.preferences_snapshot().await.unwrap().revision, scope: Scope::Fleet,
        edits: vec![PreferenceEdit { key: first.clone(), change: Change::Set(Val::MachineIcon(Some(MachineIcon::Cloud))) }] }).await;
    assert!(matches!(unpaired, Err(crate::noli_preferences::PreferenceApplyError::Invalid(message)) if message.contains("Pair this machine")));
    assert!(a.preferences_snapshot().await.unwrap().machine_icon_sync.group_id.is_none());
    pair_gateway(&a, &b).await;
    assert!(a.preferences_snapshot().await.unwrap().machine_icon_sync.group_id.is_some());
    apply(&a, Scope::Fleet, first.clone(), Change::Set(Val::MachineIcon(Some(MachineIcon::Cloud)))).await;
    apply(&b, Scope::Fleet, second.clone(), Change::Set(Val::MachineIcon(Some(MachineIcon::Shield)))).await;
    let from_a = a.machine_icons_encode_for("mesh-b").await.unwrap();
    let from_b = b.machine_icons_encode_for("mesh-a").await.unwrap();
    a.machine_icons_merge("mesh-b", from_b).await.unwrap();
    b.machine_icons_merge("mesh-a", from_a.clone()).await.unwrap();
    let mut watcher = b.replication_revision();
    watcher.borrow_and_update();
    let before = b.preferences_snapshot().await.unwrap();
    b.machine_icons_merge("mesh-a", from_a).await.unwrap();
    assert_eq!(before, b.preferences_snapshot().await.unwrap());
    assert!(!watcher.has_changed().unwrap());
    for store in [&a, &b] {
        // Settings sync was never authorized; pairing alone carried the icons.
        assert!(store.status().await.group_id.is_none());
        let snapshot = store.preferences_snapshot().await.unwrap();
        for (key, icon) in [(&first, MachineIcon::Cloud), (&second, MachineIcon::Shield)] {
            let entry = snapshot.entries.iter().find(|entry| &entry.key == key).unwrap();
            assert_eq!(entry.effective, Val::MachineIcon(Some(icon)));
            assert_eq!(entry.default_value, Val::MachineIcon(None));
            assert_eq!(entry.source, Source::Fleet);
        }
    }
    // Receipt is application, so the sender sees the peer as in sync.
    a.machine_icons_merge("mesh-b", b.machine_icons_encode_for("mesh-a").await.unwrap()).await.unwrap();
    assert_eq!(a.preferences_snapshot().await.unwrap().machine_icon_sync.peers.iter().find(|peer| peer.instance_id == "mesh-b").unwrap().status, "applied");
    apply(&b, Scope::Fleet, first.clone(), Change::Set(Val::MachineIcon(None))).await;
    a.machine_icons_merge("mesh-b", b.machine_icons_encode_for("mesh-a").await.unwrap()).await.unwrap();
    drop(a);
    drop(b);
    for (dir, id) in [(&dir_a, "a"), (&dir_b, "b")] {
        let store = NativeSettingsStore::open(dir.path(), id.into()).unwrap();
        let snapshot = store.preferences_snapshot().await.unwrap();
        assert_eq!(snapshot.entries.iter().find(|entry| entry.key == first).unwrap().effective, Val::MachineIcon(None));
        assert_eq!(snapshot.entries.iter().find(|entry| entry.key == second).unwrap().effective, Val::MachineIcon(Some(MachineIcon::Shield)));
    }
}

#[tokio::test]
async fn paired_machines_reject_non_icon_operations() {
    let dir_a = tempfile::tempdir().unwrap();
    let dir_b = tempfile::tempdir().unwrap();
    let a = NativeSettingsStore::open(dir_a.path(), "a".into()).unwrap();
    let b = NativeSettingsStore::open(dir_b.path(), "b".into()).unwrap();
    pair_gateway(&a, &b).await;
    {
        let _writer = a.writer().await;
        let guard = a.state.clone().lock_owned().await;
        let mut next = guard.clone();
        next.machine_icon_journal_mut().unwrap().append(PROFILE, &encode_key(&Key::RefreshIntervalSecs).unwrap(), DesiredValue::Set(json!({"field":"refresh_interval_secs","value":5}))).unwrap();
        drop(a.publish_async(guard, next).await.unwrap());
    }
    let error = b.machine_icons_merge("mesh-a", a.machine_icons_encode_for("mesh-b").await.unwrap()).await.unwrap_err();
    assert!(error.contains("only machine icons"));
    assert!(b.state.lock().await.machine_icon_journal().unwrap().operations.is_empty());
}

#[tokio::test]
async fn machine_icon_journal_gates_legacy_encoding_even_after_clear_and_acknowledgement() {
    use noli_ui_api::MachineIcon;
    let dir_a = tempfile::tempdir().unwrap();
    let dir_b = tempfile::tempdir().unwrap();
    let a = NativeSettingsStore::open(dir_a.path(), "a".into()).unwrap();
    let b = NativeSettingsStore::open(dir_b.path(), "b".into()).unwrap();
    a.preferences_migrate(None).await.unwrap();
    b.preferences_migrate(None).await.unwrap();
    pair(&a, &b).await;
    let key = Key::MachineIcon { machine: "server-a".into() };
    apply(&a, Scope::ThisMachine, key.clone(), Change::Set(Val::MachineIcon(Some(MachineIcon::Star)))).await;
    // Private icons do not change the signed journal or block old peers.
    assert!(a.encode_for_capabilities("mesh-b", false).await.unwrap().is_some());
    legacy_icon(&a, &key, DesiredValue::Set(json!({"field":"machine_icon","value":"cloud"}))).await;
    assert!(a.encode_for_capabilities("mesh-b", false).await.unwrap().is_none());
    let envelope = a.encode_for_capabilities("mesh-b", true).await.unwrap().unwrap();
    b.merge_from("mesh-a", envelope).await.unwrap();
    // Legacy settings-journal icons stay verifiable history but no longer decide an icon.
    assert_eq!(b.preferences_snapshot().await.unwrap().entries.iter().find(|entry| entry.key == key).map(|entry| entry.effective.clone()), None);
    assert!(b.encode_for_capabilities("mesh-a", false).await.unwrap().is_none());
    a.merge_from("mesh-b", b.encode_for("mesh-a").await.unwrap()).await.unwrap();
    legacy_icon(&a, &key, DesiredValue::Default).await;
    apply(&a, Scope::Fleet, Key::RefreshIntervalSecs, Change::Set(Val::RefreshIntervalSecs(300))).await;
    let operations = a.state.lock().await.sync.operations.len();
    assert!(a.encode_for_capabilities("mesh-b", false).await.unwrap().is_none());
    assert_eq!(operations, a.state.lock().await.sync.operations.len());
    assert!(a.encode_for_capabilities("ungranted", true).await.is_err());
    drop(a);
    let a = NativeSettingsStore::open(dir_a.path(), "a".into()).unwrap();
    assert!(a.encode_for_capabilities("mesh-b", false).await.unwrap().is_none());
    assert!(a.encode_for_capabilities("mesh-b", true).await.unwrap().is_some());
}

#[test]
fn machine_icon_keys_and_values_are_bounded_and_typed() {
    use crate::noli_preferences::{decode_key, validate_operation};
    let key = Key::MachineIcon { machine: "01a12d03-f79c-74de-836d-98e74483b311".into() };
    assert_eq!(decode_key(&encode_key(&key).unwrap()).unwrap(), key);
    for machine in ["", "server/path", "server name", "server\n", "../server"] {
        assert!(encode_key(&Key::MachineIcon { machine: machine.into() }).is_err());
    }
    assert!(encode_key(&Key::MachineIcon { machine: "x".repeat(257) }).is_err());
    let encoded = encode_key(&key).unwrap();
    for icon in ["apple", "windows", "linux", "laptop", "server", "cloud", "star", "shield", "folder", "layers"] {
        assert!(validate_operation(&encoded, &DesiredValue::Set(json!({"field":"machine_icon", "value": icon}))).is_ok());
    }
    assert!(validate_operation(&encoded, &DesiredValue::Set(json!({"field":"machine_icon", "value": null}))).is_ok());
    assert!(validate_operation(&encoded, &DesiredValue::Set(json!({"field":"machine_icon", "value":"unknown"}))).is_err());
    assert!(validate_operation(&encoded, &DesiredValue::Set(json!({"field":"task_dismissal", "value":300}))).is_err());
}

#[tokio::test]
async fn machine_icon_conflicts_use_automatic_until_explicit_choice() {
    use noli_ui_api::MachineIcon;
    let dir_a = tempfile::tempdir().unwrap();
    let dir_b = tempfile::tempdir().unwrap();
    let a = NativeSettingsStore::open(dir_a.path(), "a".into()).unwrap();
    let b = NativeSettingsStore::open(dir_b.path(), "b".into()).unwrap();
    a.preferences_migrate(None).await.unwrap();
    b.preferences_migrate(None).await.unwrap();
    pair_gateway(&a, &b).await;
    let key = Key::MachineIcon { machine: "shared-server".into() };
    apply(&a, Scope::Fleet, key.clone(), Change::Set(Val::MachineIcon(Some(MachineIcon::Apple)))).await;
    apply(&b, Scope::Fleet, key.clone(), Change::Set(Val::MachineIcon(Some(MachineIcon::Windows)))).await;
    let from_a = a.machine_icons_encode_for("mesh-b").await.unwrap();
    a.machine_icons_merge("mesh-b", b.machine_icons_encode_for("mesh-a").await.unwrap()).await.unwrap();
    b.machine_icons_merge("mesh-a", from_a).await.unwrap();
    for store in [&a, &b] {
        let snapshot = store.preferences_snapshot().await.unwrap();
        let entry = snapshot.entries.iter().find(|entry| entry.key == key).unwrap();
        assert!(entry.conflict);
        assert_eq!(entry.source, Source::Conflict);
        assert_eq!(entry.effective, Val::MachineIcon(None));
    }
    apply(&a, Scope::Fleet, key.clone(), Change::Set(Val::MachineIcon(Some(MachineIcon::Linux)))).await;
    b.machine_icons_merge("mesh-a", a.machine_icons_encode_for("mesh-b").await.unwrap()).await.unwrap();
    let snapshot = b.preferences_snapshot().await.unwrap();
    let entry = snapshot.entries.iter().find(|entry| entry.key == key).unwrap();
    assert!(!entry.conflict);
    assert_eq!(entry.effective, Val::MachineIcon(Some(MachineIcon::Linux)));
}
