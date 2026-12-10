#![allow(clippy::unwrap_used, clippy::expect_used)]
use super::rpc_catalog::fixture;
use super::*;
use noli_gateway::{ids::AccountId, policy::ScheduleMode};
use noli_ui_api::gateway::{GatewayRequest, GatewayResponse, PolicyEdit, PolicyScope};
use serde_json::json;
fn service(dir: &std::path::Path) -> Arc<GatewayService> {
    let service = Arc::new(
        GatewayService::open(
            dir,
            Arc::new(crate::secrets::FileStore::new(dir.join("secrets.json"))),
        )
        .unwrap(),
    );
    service
        .initialize_auth(noli_gateway::ids::MachineId::new("policy-local"))
        .unwrap();
    let replica = Arc::new(replica::ReplicaService::new(
        service.store().unwrap().clone(),
        Arc::new(
            crate::native_settings::NativeSettingsStore::open(dir, "policy-local".into()).unwrap(),
        ),
        service.cancellation(),
        std::sync::Weak::new(),
    ));
    service.replica.set(replica).unwrap();
    service
}
/// The app addresses machines by transport, so "this machine" must land on the
/// answering server's own Gateway profile and be resettable by its canonical path.
#[tokio::test]
async fn this_machine_scope_overrides_and_inherits_the_answering_servers_profile() {
    let dir = tempfile::tempdir().unwrap();
    let service = service(dir.path());
    let before = rpc_policy::handle_get(&service).await.unwrap();
    let set = rpc_policy::handle_set(
        &service,
        before.revision,
        PolicyScope::ThisMachine,
        PolicyEdit::Set {
            field: "schedule".into(),
            value: json!("fastest"),
        },
    )
    .await
    .unwrap();
    assert_eq!(set.scope, PolicyScope::Machine("policy-local".into()));
    assert_eq!(
        set.policy.schedule,
        noli_ui_api::gateway::ScheduleMode::Fastest
    );
    assert_eq!(
        set.overrides
            .iter()
            .map(|o| o.field.as_str())
            .collect::<Vec<_>>(),
        ["/schedule"]
    );
    assert_eq!(
        service.effective_policy().unwrap().policy.schedule,
        ScheduleMode::Fastest
    );
    let reset = rpc_policy::handle_set(
        &service,
        set.revision,
        PolicyScope::ThisMachine,
        PolicyEdit::Inherit {
            field: "/schedule".into(),
        },
    )
    .await
    .unwrap();
    assert!(reset.overrides.is_empty());
    assert_eq!(
        service.effective_policy().unwrap().policy.schedule,
        ScheduleMode::default()
    );
}
#[tokio::test]
async fn gateway_policy_rpc_preview_set_and_machine_effective_account_settings() {
    let dir = tempfile::tempdir().unwrap();
    let service = service(dir.path());
    let before = rpc_policy::handle_get(&service).await.unwrap();
    let preview = rpc_policy::handle_preview(
        &service,
        PolicyScope::Fleet,
        PolicyEdit::Set {
            field: "schedule".into(),
            value: json!("take_turns"),
        },
    )
    .await
    .unwrap();
    assert_eq!(
        preview.policy.schedule,
        noli_ui_api::gateway::ScheduleMode::TakeTurns
    );
    assert_eq!(preview.revision, before.revision);
    assert_eq!(rpc_policy::handle_get(&service).await.unwrap(), before);
    let set = rpc_policy::handle_set(
        &service,
        before.revision,
        PolicyScope::Fleet,
        PolicyEdit::Set {
            field: "schedule".into(),
            value: json!("take_turns"),
        },
    )
    .await
    .unwrap();
    assert!(set.revision > before.revision);
    assert_eq!(
        service.effective_policy().unwrap().policy.schedule,
        ScheduleMode::TakeTurns
    );
    assert!(
        rpc_policy::handle_set(
            &service,
            before.revision,
            PolicyScope::Fleet,
            PolicyEdit::Set {
                field: "schedule".into(),
                value: json!("fastest")
            }
        )
        .await
        .is_err()
    );
    let set = rpc_policy::handle_set(
        &service,
        set.revision,
        PolicyScope::Machine("policy-local".into()),
        PolicyEdit::Set {
            field: "/accounts/account/max_concurrent".into(),
            value: json!(2),
        },
    )
    .await
    .unwrap();
    assert_eq!(
        service
            .auth()
            .unwrap()
            .accounts
            .settings
            .rule(&AccountId::new("account"))
            .unwrap()
            .max_concurrent,
        Some(2)
    );
    assert_eq!(set.overrides[0].machine_label, "This machine");
    let response = rpc::handle(&service, GatewayRequest::PolicyConflicts)
        .await
        .unwrap();
    assert!(matches!(response,GatewayResponse::PolicyConflicts(conflicts) if conflicts.is_empty()));
    let stored = service.store().unwrap().clone();
    let count = stored
        .write(|db| {
            Ok(db
                .query_row(
                    "SELECT count(*) FROM replica_ops WHERE domain='gateway.policy'",
                    [],
                    |row| row.get::<_, i64>(0),
                )
                .unwrap())
        })
        .await
        .unwrap();
    assert_eq!(count, 2);
    let old = service
        .auth()
        .unwrap()
        .accounts
        .settings
        .rule(&AccountId::new("account"))
        .unwrap();
    let settings = service.auth().unwrap().accounts.settings.clone();
    tokio::task::spawn_blocking(move || {
        settings.put_rule(
            &AccountId::new("account"),
            noli_gateway::policy::AccountRule { weight: 3, ..old },
        )
    })
    .await
    .unwrap()
    .unwrap();
    assert_eq!(
        service.effective_policy().unwrap().policy.accounts[&AccountId::new("account")].weight,
        3
    );
}
#[tokio::test]
async fn gateway_policy_private_fields_never_enter_replica_or_ui() {
    let dir = tempfile::tempdir().unwrap();
    let service = service(dir.path());
    let before = rpc_policy::handle_get(&service).await.unwrap();
    assert!(
        rpc_policy::handle_set(
            &service,
            before.revision,
            PolicyScope::Fleet,
            PolicyEdit::Set {
                field: "/accounts/account/proxy".into(),
                value: json!({"kind":"direct"})
            }
        )
        .await
        .is_err()
    );
    let saved = rpc_policy::handle_set(
        &service,
        before.revision,
        PolicyScope::Machine("policy-local".into()),
        PolicyEdit::Set {
            field: "/accounts/account/proxy".into(),
            value: json!({"kind":"url","url":"http://127.0.0.1:8080"}),
        },
    )
    .await
    .unwrap();
    let encoded = serde_json::to_string(&saved).unwrap();
    assert!(!encoded.contains("127.0.0.1"));
    assert!(!encoded.contains("proxy"));
    let count = service
        .store()
        .unwrap()
        .write(|db| {
            Ok(db
                .query_row("SELECT count(*) FROM replica_ops", [], |row| {
                    row.get::<_, i64>(0)
                })
                .unwrap())
        })
        .await
        .unwrap();
    assert_eq!(count, 0);
    assert!(
        service
            .auth()
            .unwrap()
            .accounts
            .settings
            .rule(&AccountId::new("account"))
            .unwrap()
            .proxy
            .is_some()
    );
    let edit = PolicyEdit::Set {
        field: "/accounts/account/headers".into(),
        value: json!({"authorization":"private-placeholder"}),
    };
    assert!(!format!("{edit:?}").contains("private-placeholder"));
    assert!(
        rpc_policy::handle_set(
            &service,
            saved.revision,
            PolicyScope::Machine("policy-local".into()),
            edit
        )
        .await
        .is_err()
    );
}

#[tokio::test]
async fn gateway_policy_first_ready_catalog_model_seeds_suggested_role_chain() {
    use noli_gateway::{AccountStore, Channel, ProviderFamily, policy::RoleName};
    let dir = tempfile::tempdir().unwrap();
    let service = service(dir.path());
    let row = fixture::account("account", ProviderFamily::Anthropic, Channel::ApiKey { workspace_id: None });
    service.store().unwrap().upsert(row.clone()).unwrap();
    service
        .store()
        .unwrap()
        .save_catalog_snapshot(
            &row.id,
            crate::reactor::now_ms(),
            Some(vec![fixture::model("claude")]),
        )
        .unwrap();
    let view = rpc_policy::handle_get(&service).await.unwrap();
    for name in ["title", "commit", "smol", "default"] {
        let preview = view
            .preview
            .iter()
            .find(|role| role.role_label == name)
            .unwrap();
        assert!(preview.suggested);
        assert_ne!(preview.model_label, "Not available");
    }
    assert_eq!(
        service.effective_policy().unwrap().policy.roles[&RoleName::new("default")]
            .primary
            .as_str(),
        "claude"
    );
    let chosen = rpc_policy::handle_set(
        &service,
        view.revision,
        PolicyScope::Fleet,
        PolicyEdit::Set {
            field: "/roles/default".into(),
            value: json!({"primary":"claude","effort":null,"fallbacks":[]}),
        },
    )
    .await
    .unwrap();
    assert!(chosen.preview.iter().all(|role| !role.suggested));
}

#[tokio::test]
async fn remote_machine_model_edits_are_validated_for_target_scope() {
    use noli_gateway::{AccountStore, Channel, ProviderFamily};
    let dir = tempfile::tempdir().unwrap();
    let service = service(dir.path());
    let row = fixture::account("account", ProviderFamily::Anthropic, Channel::ApiKey { workspace_id: None });
    service.store().unwrap().upsert(row.clone()).unwrap();
    service
        .store()
        .unwrap()
        .save_catalog_snapshot(
            &row.id,
            crate::reactor::now_ms(),
            Some(vec![fixture::model("claude")]),
        )
        .unwrap();
    let before = rpc_policy::handle_get(&service).await.unwrap();
    for edit in [
        PolicyEdit::Set {
            field: "/models/claude".into(),
            value: serde_json::to_value(noli_gateway::policy::ModelRule {
                alias: Some("not a valid model selector".into()),
                ..Default::default()
            })
            .unwrap(),
        },
        PolicyEdit::Set {
            field: "/roles/title".into(),
            value: json!({"primary":"not a valid selector","effort":null,"fallbacks":[]}),
        },
    ] {
        assert!(
            rpc_policy::handle_preview(
                &service,
                PolicyScope::Machine("other-machine".into()),
                edit.clone()
            )
            .await
            .is_err()
        );
        assert!(
            rpc_policy::handle_set(
                &service,
                before.revision,
                PolicyScope::Machine("other-machine".into()),
                edit
            )
            .await
            .is_err()
        );
        assert_eq!(rpc_policy::handle_get(&service).await.unwrap(), before);
    }
    let edit = PolicyEdit::Set {
        field: "/roles/title".into(),
        value: json!({"primary":"remote-only-model","effort":null,"fallbacks":[]}),
    };
    let preview = rpc_policy::handle_preview(
        &service,
        PolicyScope::Machine("other-machine".into()),
        edit.clone(),
    )
    .await
    .unwrap();
    assert_eq!(preview.policy.roles["title"].primary, "remote-only-model");
    assert!(
        preview
            .preview
            .iter()
            .any(|entry| entry.model_label.contains("Will apply when")
                && entry.model_label.contains("online"))
    );
    assert_eq!(rpc_policy::handle_get(&service).await.unwrap(), before);
    let saved = rpc_policy::handle_set(
        &service,
        before.revision,
        PolicyScope::Machine("other-machine".into()),
        edit.clone(),
    )
    .await
    .unwrap();
    assert_eq!(saved.policy.roles["title"].primary, "remote-only-model");
    assert!(
        saved
            .preview
            .iter()
            .any(|entry| entry.model_label.contains("Will apply when"))
    );
    assert!(
        !rpc_policy::handle_get(&service)
            .await
            .unwrap()
            .policy
            .roles
            .contains_key("title")
    );
    assert!(
        rpc_policy::handle_preview(&service, PolicyScope::Machine("policy-local".into()), edit)
            .await
            .is_err()
    );
}

#[tokio::test]
async fn role_conflict_choices_show_distinct_catalog_model_labels() {
    use ed25519_dalek::SigningKey;
    use noli_gateway::{
        AccountStore, Channel, ProviderFamily,
        replica::{Authority, DesiredValue},
    };
    let dir = tempfile::tempdir().unwrap();
    let service = service(dir.path());
    let row = fixture::account("account", ProviderFamily::Anthropic, Channel::ApiKey { workspace_id: None });
    service.store().unwrap().upsert(row.clone()).unwrap();
    let mut first = fixture::model("first-model");
    first.display_name = Some("First friendly model".into());
    let mut second = fixture::model("second-model");
    second.display_name = Some("Second friendly model".into());
    service
        .store()
        .unwrap()
        .save_catalog_snapshot(&row.id, crate::reactor::now_ms(), Some(vec![first, second]))
        .unwrap();
    service
        .store()
        .unwrap()
        .write(|db| {
            for (name, seed, model) in [("one", 1, "first-model"), ("two", 2, "second-model")] {
                let signer = SigningKey::from_bytes(&[seed; 32]);
                let authority = Authority {
                    group: "fixture".into(),
                    local_author: name.into(),
                    local_key: signer.verifying_key(),
                    members: std::collections::BTreeMap::new(),
                };
                noli_gateway::policy::replicate::append(
                    db,
                    &authority,
                    &signer,
                    "fleet".into(),
                    "/roles/title".into(),
                    DesiredValue::Set(json!({"primary":model,"effort":null,"fallbacks":[]})),
                    1,
                )
                .unwrap();
            }
            Ok(())
        })
        .await
        .unwrap();
    let view = rpc_policy::handle_get(&service).await.unwrap();
    let conflict = view
        .conflicts
        .iter()
        .find(|conflict| conflict.field == "/roles/title")
        .unwrap();
    assert_eq!(conflict.options.len(), 2);
    let labels = conflict
        .options
        .iter()
        .map(|option| option.value_label.as_str())
        .collect::<std::collections::BTreeSet<_>>();
    assert_eq!(
        labels,
        ["First friendly model", "Second friendly model"]
            .into_iter()
            .collect()
    );
}

#[tokio::test]
async fn machine_lan_payload_stays_local_through_preview_save_restart_and_reset() {
    use noli_gateway::{AccountStore, Channel, ProviderFamily};
    let dir = tempfile::tempdir().unwrap();
    let service = service(dir.path());
    let row = fixture::account("account", ProviderFamily::Anthropic, Channel::ApiKey { workspace_id: None });
    service.store().unwrap().upsert(row.clone()).unwrap();
    service
        .store()
        .unwrap()
        .save_catalog_snapshot(
            &row.id,
            crate::reactor::now_ms(),
            Some(vec![fixture::model("claude")]),
        )
        .unwrap();
    let before = rpc_policy::handle_get(&service).await.unwrap();
    let mut rule = noli_gateway::policy::ModelRule::default();
    rule.payload_overrides
        .insert("endpoint".into(), json!("http://192.168.1.2:8080"));
    let edit = PolicyEdit::Set {
        field: "/models/claude".into(),
        value: serde_json::to_value(rule).unwrap(),
    };
    let scope = PolicyScope::Machine("policy-local".into());
    let preview = rpc_policy::handle_preview(&service, scope.clone(), edit.clone())
        .await
        .unwrap();
    assert_eq!(
        preview.policy.models["claude"].payload_overrides["endpoint"],
        json!("http://192.168.1.2:8080")
    );
    assert_eq!(rpc_policy::handle_get(&service).await.unwrap(), before);
    let saved = rpc_policy::handle_set(&service, before.revision, scope.clone(), edit)
        .await
        .unwrap();
    drop(service);
    let service = self::service(dir.path());
    let restored = rpc_policy::handle_get(&service).await.unwrap();
    assert_eq!(restored.revision, saved.revision);
    assert_eq!(
        restored.policy.models["claude"].payload_overrides["endpoint"],
        json!("http://192.168.1.2:8080")
    );
    service
        .store()
        .unwrap()
        .write(|db| {
            assert_eq!(
                db.query_row(
                    "SELECT count(*) FROM replica_ops WHERE key='/models/claude'",
                    [],
                    |row| row.get::<_, i64>(0)
                )
                .unwrap(),
                0
            );
            assert_eq!(
                noli_gateway::policy::settings::snapshot(db, "policy-local")?
                    .policy
                    .models[&noli_gateway::policy::ModelPattern::new("claude")]
                    .payload_overrides["endpoint"],
                json!("http://192.168.1.2:8080")
            );
            assert!(
                !noli_gateway::policy::settings::snapshot(db, "peer")?
                    .policy
                    .models
                    .contains_key(&noli_gateway::policy::ModelPattern::new("claude"))
            );
            Ok(())
        })
        .await
        .unwrap();
    rpc_policy::handle_set(
        &service,
        saved.revision,
        scope,
        PolicyEdit::Default {
            field: "/models/claude".into(),
        },
    )
    .await
    .unwrap();
    service
        .store()
        .unwrap()
        .write(|db| {
            assert_eq!(
                db.query_row(
                    "SELECT count(*) FROM replica_ops WHERE key='/models/claude'",
                    [],
                    |row| row.get::<_, i64>(0)
                )
                .unwrap(),
                0
            );
            assert!(
                noli_gateway::policy::settings::snapshot(db, "policy-local")?
                    .policy
                    .models[&noli_gateway::policy::ModelPattern::new("claude")]
                    .payload_overrides
                    .is_empty()
            );
            Ok(())
        })
        .await
        .unwrap();
}

#[tokio::test]
async fn local_payload_inherit_removes_prior_machine_journal_choice() {
    let dir = tempfile::tempdir().unwrap();
    let service = service(dir.path());
    let scope = PolicyScope::Machine("policy-local".into());
    let before = rpc_policy::handle_get(&service).await.unwrap();
    let public = noli_gateway::policy::ModelRule {
        display_name: Some("Previous machine choice".into()),
        ..Default::default()
    };
    let saved = rpc_policy::handle_set(
        &service,
        before.revision,
        scope.clone(),
        PolicyEdit::Set {
            field: "/models/model".into(),
            value: serde_json::to_value(public).unwrap(),
        },
    )
    .await
    .unwrap();
    let mut local = noli_gateway::policy::ModelRule::default();
    local
        .payload_overrides
        .insert("endpoint".into(), json!("http://192.168.1.2:8080"));
    let saved = rpc_policy::handle_set(
        &service,
        saved.revision,
        scope.clone(),
        PolicyEdit::Set {
            field: "/models/model".into(),
            value: serde_json::to_value(local).unwrap(),
        },
    )
    .await
    .unwrap();
    let inherited = rpc_policy::handle_set(
        &service,
        saved.revision,
        scope,
        PolicyEdit::Inherit {
            field: "/models/model".into(),
        },
    )
    .await
    .unwrap();
    assert!(!inherited.policy.models.contains_key("model"));
    assert!(
        !rpc_policy::handle_get(&service)
            .await
            .unwrap()
            .policy
            .models
            .contains_key("model")
    );
    service
        .store()
        .unwrap()
        .write(|db| {
            assert_eq!(
                db.query_row(
                    "SELECT count(*) FROM replica_ops WHERE key='/models/model'",
                    [],
                    |row| row.get::<_, i64>(0)
                )
                .unwrap(),
                1
            );
            Ok(())
        })
        .await
        .unwrap();
}

#[tokio::test]
async fn object_conflict_choices_describe_changed_values() {
    use ed25519_dalek::SigningKey;
    use noli_gateway::replica::{Authority, DesiredValue};
    let dir = tempfile::tempdir().unwrap();
    let service = service(dir.path());
    service
        .store()
        .unwrap()
        .write(|db| {
            for (name, seed, max_wait) in [("one", 1, 10), ("two", 2, 20)] {
                let signer = SigningKey::from_bytes(&[seed; 32]);
                let authority = Authority {
                    group: "fixture".into(),
                    local_author: name.into(),
                    local_key: signer.verifying_key(),
                    members: std::collections::BTreeMap::new(),
                };
                noli_gateway::policy::replicate::append(
                    db,
                    &authority,
                    &signer,
                    "fleet".into(),
                    "/patience".into(),
                    DesiredValue::Set(json!({"max_wait_s":max_wait,"accounts_per_round":null})),
                    1,
                )
                .unwrap();
            }
            Ok(())
        })
        .await
        .unwrap();
    let view = rpc_policy::handle_get(&service).await.unwrap();
    let conflict = view
        .conflicts
        .iter()
        .find(|entry| entry.field == "/patience")
        .unwrap();
    assert_eq!(conflict.options.len(), 2);
    assert_ne!(
        conflict.options[0].value_label,
        conflict.options[1].value_label
    );
    assert!(
        conflict
            .options
            .iter()
            .all(|entry| entry.value_label.contains("max wait s")
                && !entry.value_label.contains("Custom setting"))
    );
}

#[tokio::test]
async fn disabling_last_seeded_account_allows_unready_roles_with_fallback_preview() {
    use noli_gateway::{AccountStore, Channel, ProviderFamily};
    let dir = tempfile::tempdir().unwrap();
    let service = service(dir.path());
    let row = fixture::account("account", ProviderFamily::Anthropic, Channel::ApiKey { workspace_id: None });
    service.store().unwrap().upsert(row.clone()).unwrap();
    service
        .store()
        .unwrap()
        .save_catalog_snapshot(
            &row.id,
            crate::reactor::now_ms(),
            Some(vec![fixture::model("claude")]),
        )
        .unwrap();
    let before = rpc_policy::handle_get(&service).await.unwrap();
    assert_eq!(before.policy.roles["default"].primary, "claude");
    let edit = PolicyEdit::Set {
        field: "/accounts/account/enabled".into(),
        value: json!(false),
    };
    let scope = PolicyScope::Machine("policy-local".into());
    let preview = rpc_policy::handle_preview(&service, scope.clone(), edit.clone())
        .await
        .unwrap();
    assert!(!preview.policy.accounts["account"].enabled);
    assert!(
        preview
            .preview
            .iter()
            .any(|entry| entry.model_label == "title has no available model; falls back to claude")
    );
    assert_eq!(rpc_policy::handle_get(&service).await.unwrap(), before);
    let saved = rpc_policy::handle_set(&service, before.revision, scope, edit)
        .await
        .unwrap();
    assert!(!saved.policy.accounts["account"].enabled);
    assert!(saved.preview.iter().any(|entry| entry.model_label
        == "default has no available model; falls back to none configured"));
    assert_eq!(
        service.effective_policy().unwrap().policy.roles
            [&noli_gateway::policy::RoleName::new("default")]
            .primary
            .as_str(),
        "claude"
    );
}

#[tokio::test]
async fn unrelated_edits_preserve_unready_role_and_describe_its_ready_fallback() {
    use noli_gateway::{AccountStore, Channel, ProviderFamily};
    let dir = tempfile::tempdir().unwrap();
    let service = service(dir.path());
    let row = fixture::account("account", ProviderFamily::Anthropic, Channel::ApiKey { workspace_id: None });
    service.store().unwrap().upsert(row.clone()).unwrap();
    let mut model = fixture::model("claude");
    model.display_name = Some("Ready fallback".into());
    service
        .store()
        .unwrap()
        .save_catalog_snapshot(&row.id, crate::reactor::now_ms(), Some(vec![model]))
        .unwrap();
    rpc_policy::handle_get(&service).await.unwrap();
    let replica = service.replica().unwrap().clone();
    tokio::task::spawn_blocking(move || {
        replica.policy_transaction(|db, authority, signer| {
            noli_gateway::policy::replicate::append(
                db,
                authority,
                signer,
                "fleet".into(),
                "/roles/title".into(),
                noli_gateway::replica::DesiredValue::Set(
                    json!({"primary":"offline-model","effort":null,"fallbacks":[]}),
                ),
                crate::reactor::now_ms(),
            )
            .unwrap();
            Ok(())
        })
    })
    .await
    .unwrap()
    .unwrap();
    let before = rpc_policy::handle_get(&service).await.unwrap();
    let edit = PolicyEdit::Set {
        field: "/schedule".into(),
        value: json!("take_turns"),
    };
    let preview = rpc_policy::handle_preview(&service, PolicyScope::Fleet, edit.clone())
        .await
        .unwrap();
    let title = preview
        .preview
        .iter()
        .find(|entry| entry.role_label == "title")
        .unwrap();
    assert_eq!(
        title.model_label,
        "title has no available model; falls back to Ready fallback"
    );
    assert_eq!(preview.policy.roles["title"].primary, "offline-model");
    let saved = rpc_policy::handle_set(&service, before.revision, PolicyScope::Fleet, edit)
        .await
        .unwrap();
    assert_eq!(
        saved.policy.schedule,
        noli_ui_api::gateway::ScheduleMode::TakeTurns
    );
    assert_eq!(saved.policy.roles["title"].primary, "offline-model");
    let invalid_role = PolicyEdit::Set {
        field: "/roles/title".into(),
        value: json!({"primary":"another-unready-model","effort":null,"fallbacks":[]}),
    };
    assert!(
        rpc_policy::handle_preview(&service, PolicyScope::Fleet, invalid_role.clone())
            .await
            .is_err()
    );
    assert!(
        rpc_policy::handle_set(&service, saved.revision, PolicyScope::Fleet, invalid_role)
            .await
            .is_err()
    );
    assert_eq!(
        rpc_policy::handle_get_scoped(&service, PolicyScope::Fleet).await.unwrap(),
        saved
    );
}

#[tokio::test]
async fn fleet_reads_and_edits_remain_independent_of_host_overrides() {
    let dir = tempfile::tempdir().unwrap();
    let service = service(dir.path());
    let initial = rpc_policy::handle_get(&service).await.unwrap();
    let host = rpc_policy::handle_set(
        &service, initial.revision, PolicyScope::ThisMachine,
        PolicyEdit::Set { field: "/schedule".into(), value: json!("fastest") },
    ).await.unwrap();
    let fleet = rpc_policy::handle_get_scoped(&service, PolicyScope::Fleet).await.unwrap();
    assert_eq!(fleet.scope, PolicyScope::Fleet);
    assert_eq!(fleet.policy.schedule, noli_ui_api::gateway::ScheduleMode::ExpiringSoonest);
    assert!(fleet.overrides.is_empty());
    let saved = rpc_policy::handle_set(
        &service, host.revision, PolicyScope::Fleet,
        PolicyEdit::Set { field: "/schedule".into(), value: json!("take_turns") },
    ).await.unwrap();
    assert_eq!(saved.scope, PolicyScope::Fleet);
    assert_eq!(saved.policy.schedule, noli_ui_api::gateway::ScheduleMode::TakeTurns);
    let host = rpc_policy::handle_get(&service).await.unwrap();
    assert_eq!(host.policy.schedule, noli_ui_api::gateway::ScheduleMode::Fastest);
    assert_eq!(host.fleet_policy.schedule, noli_ui_api::gateway::ScheduleMode::TakeTurns);
    let inherited = rpc_policy::handle_set(
        &service, host.revision, PolicyScope::ThisMachine,
        PolicyEdit::Inherit { field: "/schedule".into() },
    ).await.unwrap();
    assert_eq!(inherited.policy.schedule, noli_ui_api::gateway::ScheduleMode::TakeTurns);
    assert!(inherited.overrides.is_empty());
}

#[tokio::test]
async fn offline_machine_alias_edits_do_not_validate_answering_machines_catalog() {
    use noli_gateway::{AccountStore, Channel, ProviderFamily};
    let dir = tempfile::tempdir().unwrap();
    let service = service(dir.path());
    let row = fixture::account("account", ProviderFamily::Anthropic, Channel::ApiKey { workspace_id: None });
    service.store().unwrap().upsert(row.clone()).unwrap();
    service.store().unwrap().save_catalog_snapshot(
        &row.id, crate::reactor::now_ms(),
        Some(vec![fixture::model("claude"), fixture::model("local-only")]),
    ).unwrap();
    let before = rpc_policy::handle_get(&service).await.unwrap();
    let edit = PolicyEdit::Set {
        field: "/models/claude".into(),
        value: serde_json::to_value(noli_gateway::policy::ModelRule {
            alias: Some("local-only".into()), ..Default::default()
        }).unwrap(),
    };
    assert!(rpc_policy::handle_preview(&service, PolicyScope::ThisMachine, edit.clone()).await.is_err());
    let scope = PolicyScope::Machine("offline-machine".into());
    let saved = rpc_policy::handle_set(&service, before.revision, scope.clone(), edit).await.unwrap();
    assert_eq!(saved.policy.models["claude"].alias.as_deref(), Some("local-only"));
    let reread = rpc_policy::handle_get_scoped(&service, scope).await.unwrap();
    assert_eq!(reread, saved);
    let local = rpc_policy::handle_get(&service).await.unwrap();
    assert!(!local.policy.models.contains_key("claude"));
}

#[tokio::test]
async fn effort_policy_rpc_filters_picker_retains_settings_support_and_resets_machine_rules() {
    use noli_gateway::{AccountStore, Channel, ProviderFamily, Effort};
    use noli_gateway::translate::effort::{EffortEncoding, EffortMapping};
    let dir = tempfile::tempdir().unwrap();
    let service = service(dir.path());
    let row = fixture::account("account", ProviderFamily::Anthropic, Channel::ApiKey { workspace_id: None });
    service.store().unwrap().upsert(row.clone()).unwrap();
    let mut model = fixture::model("claude");
    let caps = model.capabilities.as_mut().unwrap();
    caps.reasoning = true;
    caps.efforts = vec![Effort::None, Effort::Low, Effort::High];
    caps.effort_mapping = Some(EffortMapping {
        levels: [(Effort::None, EffortEncoding::Disabled), (Effort::Low, EffortEncoding::Level(Effort::Low)),
            (Effort::High, EffortEncoding::Level(Effort::High))].into(), budget_range: None,
    });
    service.store().unwrap().save_catalog_snapshot(&row.id, crate::reactor::now_ms(), Some(vec![model])).unwrap();
    let before = rpc_policy::handle_get(&service).await.unwrap();
    assert_eq!(before.policy.default_effort, "auto");
    let fleet = rpc_policy::handle_set(&service, before.revision, PolicyScope::Fleet, PolicyEdit::Set {
        field: "/default_effort".into(), value: json!("high"),
    }).await.unwrap();
    let disabled = rpc_policy::handle_set(&service, fleet.revision, PolicyScope::Fleet, PolicyEdit::Set {
        field: "/models/anthropic~1*".into(), value: serde_json::to_value(noli_gateway::ModelRule {
            disabled_efforts: [Effort::High].into(), ..Default::default()
        }).unwrap(),
    }).await.unwrap();
    assert_eq!(disabled.policy.models["anthropic/*"].disabled_efforts, ["high"]);
    let picker_service = service.clone();
    let picker = tokio::task::spawn_blocking(move || omp_projection::picker(&picker_service)).await.unwrap();
    assert_eq!(picker.default_effort, "high");
    assert_eq!(picker.models[0].thinking_levels, ["none", "low"]);
    assert!(picker.roles.iter().any(|role| role.name == "default" && role.thinking.is_none()));
    let models = rpc_catalog::handle_list(&service, PolicyScope::Fleet).await.unwrap();
    assert_eq!(models[0].reasoning_levels, ["none", "low", "high"]);
    assert_eq!(models[0].allowed_reasoning_levels, ["none", "low"]);
    let local = rpc_policy::handle_set(&service, disabled.revision, PolicyScope::ThisMachine, PolicyEdit::Default {
        field: "/models/anthropic~1*".into(),
    }).await.unwrap();
    assert!(local.policy.models["anthropic/*"].disabled_efforts.is_empty());
    assert_eq!(local.fleet_policy.models["anthropic/*"].disabled_efforts, ["high"]);
    assert_eq!(rpc_catalog::handle_list(&service, PolicyScope::ThisMachine).await.unwrap()[0].allowed_reasoning_levels,
        ["none", "low", "high"]);
    let restored = rpc_policy::handle_set(&service, local.revision, PolicyScope::ThisMachine, PolicyEdit::Inherit {
        field: "/models/anthropic~1*".into(),
    }).await.unwrap();
    assert_eq!(restored.policy.models["anthropic/*"].disabled_efforts, ["high"]);
    for edit in [
        PolicyEdit::Set { field: "/default_effort".into(), value: json!("inherit") },
        PolicyEdit::Set { field: "/models/*".into(), value: json!({"disabled_efforts":["auto"]}) },
    ] {
        assert!(rpc_policy::handle_set(&service, restored.revision, PolicyScope::Fleet, edit).await.is_err());
    }
}

#[tokio::test]
async fn favorite_policy_rpc_projects_exact_picker_ids_and_inherits_without_enabling_models_or_quota_churn() {
    use noli_gateway::{AccountStore, Channel, ProviderFamily};
    use noli_gateway::quota::{QuotaObservation, QuotaReader, QuotaSource, QuotaWindow};
    let dir = tempfile::tempdir().unwrap();
    let service = service(dir.path());
    let store = service.store().unwrap().clone();
    let row = fixture::account("account", ProviderFamily::Anthropic, Channel::ApiKey { workspace_id: None });
    store.upsert(row.clone()).unwrap();
    store.save_catalog_snapshot(&row.id, crate::reactor::now_ms(),
        Some(vec![fixture::model("work/claude~preview"), fixture::model("second")])).unwrap();
    let initial = rpc_policy::handle_get(&service).await.unwrap();
    let original_models = rpc_catalog::handle_list(&service, PolicyScope::ThisMachine).await.unwrap();
    let pick = || {
        let service = service.clone();
        tokio::task::spawn_blocking(move || omp_projection::picker(&service))
    };
    let original_picker = pick().await.unwrap();
    assert!(original_picker.favorites.is_empty());
    let field = "/favorite_models/work~1claude~0preview";
    let selector = "work/claude~preview";
    let picker_id = "noli-anthropic/work/claude~preview";
    let preview = rpc_policy::handle_preview(&service, PolicyScope::Fleet, PolicyEdit::Set {
        field: field.into(), value: json!(true),
    }).await.unwrap();
    assert_eq!(preview.policy.favorite_models.get(selector), Some(&true));
    assert_eq!(preview.revision, initial.revision);
    assert!(pick().await.unwrap().favorites.is_empty());
    let fleet = rpc_policy::handle_set(&service, initial.revision, PolicyScope::Fleet, PolicyEdit::Set {
        field: field.into(), value: json!(true),
    }).await.unwrap();
    assert_eq!(service.effective_policy().unwrap().policy.favorite_models.get(selector), Some(&true));
    let visible = pick().await.unwrap();
    assert_eq!(visible.favorites, [picker_id]);
    assert_eq!(visible.models, original_picker.models);
    assert_eq!(visible.roles, original_picker.roles);
    assert_eq!(rpc_catalog::handle_list(&service, PolicyScope::ThisMachine).await.unwrap(), original_models);
    let local = rpc_policy::handle_set(&service, fleet.revision, PolicyScope::ThisMachine, PolicyEdit::Set {
        field: field.into(), value: json!(false),
    }).await.unwrap();
    assert_eq!(local.policy.favorite_models.get(selector), Some(&false));
    assert_eq!(local.fleet_policy.favorite_models.get(selector), Some(&true));
    assert!(local.overrides.iter().any(|entry| entry.field == field));
    assert!(pick().await.unwrap().favorites.is_empty());
    let reset = rpc_policy::handle_set(&service, local.revision, PolicyScope::ThisMachine, PolicyEdit::Inherit {
        field: field.into(),
    }).await.unwrap();
    assert!(!reset.overrides.iter().any(|entry| entry.field == field));
    assert_eq!(pick().await.unwrap().favorites, [picker_id]);
    let unfavored = rpc_policy::handle_set(&service, reset.revision, PolicyScope::Fleet, PolicyEdit::Set {
        field: field.into(), value: json!(false),
    }).await.unwrap();
    assert!(pick().await.unwrap().favorites.is_empty());
    let disabled = rpc_policy::handle_set(&service, unfavored.revision, PolicyScope::ThisMachine, PolicyEdit::Set {
        field: "/models/work~1claude~0preview".into(),
        value: serde_json::to_value(noli_gateway::ModelRule { hidden: true, ..Default::default() }).unwrap(),
    }).await.unwrap();
    // Disabled discovery remains editable; the favorite cannot restore availability.
    let favored = rpc_policy::handle_set(&service, disabled.revision, PolicyScope::Fleet, PolicyEdit::Set {
        field: field.into(), value: json!(true),
    }).await.unwrap();
    assert_eq!(favored.policy.favorite_models.get(selector), Some(&true));
    let visible = pick().await.unwrap();
    assert!(visible.favorites.is_empty());
    assert!(visible.models.iter().all(|model| model.id != picker_id));
    let discovered = rpc_catalog::handle_list(&service, PolicyScope::ThisMachine).await.unwrap();
    let disabled_model = discovered.iter().find(|model| model.id == selector).unwrap();
    assert!(!disabled_model.enabled);
    let routing_service = service.clone();
    tokio::task::spawn_blocking(move || {
        let config = routing_service.router().unwrap().config();
        assert!(config.catalog.resolve(selector, &fixture::scope(None), crate::reactor::now_ms()).is_err());
    }).await.unwrap();
    let enabled = rpc_policy::handle_set(&service, favored.revision, PolicyScope::ThisMachine, PolicyEdit::Inherit {
        field: "/models/work~1claude~0preview".into(),
    }).await.unwrap();
    assert_eq!(pick().await.unwrap().favorites, [picker_id]);
    let dormant = rpc_policy::handle_set(&service, enabled.revision, PolicyScope::Fleet, PolicyEdit::Set {
        field: "/favorite_models/not-discovered-here".into(), value: json!(true),
    }).await.unwrap();
    assert_eq!(dormant.policy.favorite_models.get("not-discovered-here"), Some(&true));
    assert_eq!(pick().await.unwrap().favorites, [picker_id]);
    let generation = store.catalog_generation();
    let policy = service.effective_policy().unwrap();
    let router_service = service.clone();
    let config = tokio::task::spawn_blocking(move || router_service.router().unwrap().config()).await.unwrap();
    let quota_store = store.clone();
    tokio::task::spawn_blocking(move || {
        let reader = QuotaReader::new(quota_store);
        let now = crate::reactor::now_ms();
        for offset in 0..12 {
            reader.observe(&row.id, QuotaObservation {
                windows: vec![QuotaWindow { window: "5h".into(), used_bp: Some(10_000),
                    resets_ms: Some(now + 3_600_000), limit_window_seconds: Some(18_000) }],
                credits: vec![], retry_after_ms: None, observed_ms: now + offset, source: QuotaSource::Probe,
                unified: None,
            }).unwrap();
        }
    }).await.unwrap();
    assert_eq!(store.catalog_generation(), generation);
    assert_eq!(service.effective_policy().unwrap(), policy);
    let router_service = service.clone();
    let current_config = tokio::task::spawn_blocking(move || router_service.router().unwrap().config()).await.unwrap();
    assert!(Arc::ptr_eq(&config, &current_config), "quota observations must not rebuild routing/catalog projections");
    assert_eq!(pick().await.unwrap().favorites, [picker_id]);
    store.write(|db| {
        let operations: i64 = db.query_row(
            "SELECT count(*) FROM replica_ops WHERE domain='gateway.policy' AND key LIKE '/favorite_models/%'",
            [], |row| row.get(0),
        ).unwrap();
        assert_eq!(operations, 6);
        Ok(())
    }).await.unwrap();
}

#[tokio::test]
async fn favorite_policy_rpc_rejects_wildcards_unknown_fields_and_non_boolean_values_without_writing() {
    let dir = tempfile::tempdir().unwrap();
    let service = service(dir.path());
    let before = rpc_policy::handle_get(&service).await.unwrap();
    for edit in [
        PolicyEdit::Set { field: "/favorite_models/*".into(), value: json!(true) },
        PolicyEdit::Set { field: "/favorite_models/provider~1*".into(), value: json!(true) },
        PolicyEdit::Set { field: "/favorite_models/invalid selector".into(), value: json!(true) },
        PolicyEdit::Set { field: "/favorite_models/known/unknown".into(), value: json!(true) },
        PolicyEdit::Set { field: "/unknown_favorites/known".into(), value: json!(true) },
        PolicyEdit::Set { field: "/favorite_models/known".into(), value: json!("true") },
        PolicyEdit::Default { field: "/favorite_models/*".into() },
        PolicyEdit::Inherit { field: "/favorite_models/*".into() },
    ] {
        assert!(rpc_policy::handle_preview(&service, PolicyScope::Fleet, edit.clone()).await.is_err());
        assert!(rpc_policy::handle_set(&service, before.revision, PolicyScope::ThisMachine, edit).await.is_err());
    }
    assert_eq!(rpc_policy::handle_get(&service).await.unwrap(), before);
    service.store().unwrap().write(|db| {
        let operations: i64 = db.query_row("SELECT count(*) FROM replica_ops", [], |row| row.get(0)).unwrap();
        assert_eq!(operations, 0);
        Ok(())
    }).await.unwrap();
}

#[tokio::test]
async fn picker_preserves_global_default_when_catalog_projection_fails() {
    use noli_gateway::{AccountStore, Channel, ProviderFamily};
    let dir = tempfile::tempdir().unwrap();
    let service = service(dir.path());
    let row = fixture::account("account", ProviderFamily::Anthropic, Channel::ApiKey { workspace_id: None });
    let store = service.store().unwrap().clone();
    store.upsert(row.clone()).unwrap();
    store.save_catalog_snapshot(&row.id, crate::reactor::now_ms(),
        Some(vec![fixture::model("first"), fixture::model("second")])).unwrap();
    let mut policy = noli_gateway::RoutingPolicy { default_effort: "max".into(), ..Default::default() };
    policy.models.insert(noli_gateway::ModelPattern::new("first"), noli_gateway::ModelRule {
        alias: Some("second".into()), ..Default::default()
    });
    store.set_policy(store.policy().unwrap().revision, policy).unwrap();
    let picker = tokio::task::spawn_blocking(move || omp_projection::picker(&service)).await.unwrap();
    assert!(picker.models.is_empty());
    assert!(picker.error.is_some());
    assert_eq!(picker.default_effort, "max");
}

/// An older member rejects an unknown policy key and would stop receiving
/// this machine's replication, so `/api_key_fallback` is written only after
/// every member receiving policy answered the capability probe.
#[tokio::test]
async fn api_key_fallback_waits_for_every_policy_member_to_advertise_support() {
    let dir = tempfile::tempdir().unwrap();
    let service = Arc::new(
        GatewayService::open(dir.path(), Arc::new(crate::secrets::FileStore::new(dir.path().join("secrets.json")))).unwrap(),
    );
    service.initialize_auth(noli_gateway::ids::MachineId::new("policy-local")).unwrap();
    let settings = Arc::new(crate::native_settings::NativeSettingsStore::open(dir.path(), "policy-local".into()).unwrap());
    let replica = Arc::new(replica::ReplicaService::new(
        service.store().unwrap().clone(), settings.clone(), service.cancellation(), std::sync::Weak::new(),
    ));
    service.replica.set(replica.clone()).unwrap();
    let set = |scope: PolicyScope, value: bool| {
        let service = service.clone();
        async move {
            let revision = rpc_policy::handle_get(&service).await.unwrap().revision;
            rpc_policy::handle_set(&service, revision, scope, PolicyEdit::Set { field: "api_key_fallback".into(), value: json!(value) }).await
        }
    };
    let initial = rpc_policy::handle_get(&service).await.unwrap();
    assert!(initial.policy.api_key_fallback && initial.fleet_policy.api_key_fallback, "on by default");
    // Alone, nothing can be stalled.
    assert!(!set(PolicyScope::Fleet, false).await.unwrap().policy.api_key_fallback);

    let peer_dir = tempfile::tempdir().unwrap();
    let peer = crate::native_settings::NativeSettingsStore::open(peer_dir.path(), "policy-peer".into()).unwrap();
    settings.authorize("mesh-peer".into(), peer.identity().await.unwrap(), "fleet".into(), "Older laptop".into(), true).await.unwrap();
    replica.heard_from("mesh-peer").await;
    let revision = rpc_policy::handle_get(&service).await.unwrap().revision;
    for scope in [PolicyScope::Fleet, PolicyScope::ThisMachine] {
        let error = set(scope, true).await.unwrap_err();
        let crate::runtime::Failure::Other { code, message, .. } = error else { panic!("{error:?}") };
        assert_eq!(code, "gateway.policy_conflict");
        assert!(message.contains("must be online and running the latest Noli"), "{message}");
    }
    let unchanged = rpc_policy::handle_get(&service).await.unwrap();
    assert_eq!(unchanged.revision, revision, "a refused edit writes nothing");
    assert!(!unchanged.policy.api_key_fallback);
    // Other fields never wait for the probe.
    rpc_policy::handle_set(&service, revision, PolicyScope::Fleet, PolicyEdit::Set { field: "keep_conversations_together".into(), value: json!(false) }).await.unwrap();

    // An older peer answers the probe as an invalid sync payload.
    let probe = || noli_ui_api::GatewaySyncPayload(json!({"gateway_policy_capabilities": 1}));
    replica.policy_capabilities_disabled.store(true, std::sync::atomic::Ordering::Release);
    let refused = replica.exchange("mesh-peer".into(), probe()).await.unwrap_err();
    assert!(matches!(refused, crate::runtime::Failure::Other { code: "gateway.sync_invalid", .. }), "{refused:?}");
    replica.policy_capabilities_disabled.store(false, std::sync::atomic::Ordering::Release);
    assert!(set(PolicyScope::Fleet, true).await.is_err());
    // The peer's own probe proves it accepts the field.
    replica.exchange("mesh-peer".into(), probe()).await.unwrap();
    assert!(set(PolicyScope::Fleet, true).await.unwrap().policy.api_key_fallback);
    assert!(!set(PolicyScope::ThisMachine, false).await.unwrap().policy.api_key_fallback);
}
