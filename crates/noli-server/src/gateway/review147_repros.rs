use super::*;

#[tokio::test]
async fn review147_unpaired_rejected_refresh_marks_needs_sign_in() {
    let mock = MockNative::start().await;
    let a = Node::new("a", &mock);
    let fresh = client(&mock).login(ProviderFamily::OpenAi, &AccountId::generate(), Default::default(), Arc::new(|_| {}), &CancellationToken::new()).await.unwrap();
    let record = a
        .accounts
        .save(
            ProviderFamily::OpenAi,
            Channel::Subscription,
            "Single".into(),
            SecretSyncScope::Fleet,
            SecretMaterial::OAuth(fresh),
            None,
        )
        .await
        .unwrap();
    mock.revoke_all();
    let _ = a.accounts.access.force_refresh(&record.id).await;
    assert!(
        matches!(
            a.accounts.accounts.get(&record.id).unwrap().state,
            AccountState::NeedsSignIn { .. }
        ),
        "unpaired rejected token family remains Ready"
    );
}

#[tokio::test]
async fn review147_native_revoke_reaches_remote_holder() {
    let mock = MockNative::start().await;
    let [a, b, c] = fleet(&mock).await;
    let record = login(&b, &mock).await;
    exchange(&b, &a).await;
    exchange(&b, &c).await;
    a.replica.settings.revoke("c").await.unwrap();
    a.sync.tick().await.unwrap();
    exchange(&a, &b).await;
    assert_eq!(
        mock.stats().refreshes,
        1,
        "native membership revocation did not rotate on remote holder"
    );
    assert!(
        !b.head(&record.id)
            .await
            .recipients
            .iter()
            .any(|r| r.instance_id == "c")
    );
    // Reauthorization by the same issuer supersedes its prior native revocation.
    a.authorize(&c).await;
    a.sync.tick().await.unwrap();
    exchange(&a, &b).await;
    assert!(
        b.head(&record.id)
            .await
            .recipients
            .iter()
            .any(|r| r.instance_id == "c")
    );
    assert_eq!(mock.stats().refreshes, 1);
}

#[tokio::test]
async fn review147_regrant_restores_recipient() {
    let mock = MockNative::start().await;
    let [a, b, c] = fleet(&mock).await;
    let record = login(&a, &mock).await;
    exchange(&a, &b).await;
    exchange(&a, &c).await;
    a.replica
        .set_grants(
            "c".into(),
            vec![noli_ui_api::gateway::GatewayDomain::Secrets],
            false,
        )
        .await
        .unwrap();
    a.sync.tick().await.unwrap();
    a.replica
        .set_grants(
            "c".into(),
            vec![noli_ui_api::gateway::GatewayDomain::Secrets],
            true,
        )
        .await
        .unwrap();
    a.sync.tick().await.unwrap();
    assert!(
        a.head(&record.id)
            .await
            .recipients
            .iter()
            .any(|r| r.instance_id == "c"),
        "restored grant still excluded by permanent revocation notice"
    );
    exchange(&a, &b).await;
    assert!(
        b.head(&record.id)
            .await
            .recipients
            .iter()
            .any(|r| r.instance_id == "c")
    );
}

#[tokio::test]
async fn review147_new_recipient_key_gets_resealed() {
    let mock = MockNative::start().await;
    let [a, b, _c] = fleet(&mock).await;
    let record = login(&a, &mock).await;
    exchange(&a, &b).await;
    let new_key = sync::seal::MachineKey::generate().unwrap();
    let value = SecretOp::Key {
        instance_id: "b".into(),
        public_key: new_key.public(),
    };
    b.replica
        .append(
            Domain::Secrets,
            value.key(),
            serde_json::to_value(value).unwrap(),
        )
        .await
        .unwrap();
    exchange(&a, &b).await;
    a.sync.tick().await.unwrap();
    let envelope = a.head(&record.id).await;
    assert!(
        sync::seal::unseal::<()>("fleet", "b", &new_key, &envelope).is_ok(),
        "public-key replacement leaves old wrapping key indefinitely"
    );
}

#[tokio::test]
async fn review147_same_sequence_reconnect_clears_needs_sign_in() {
    let mock = MockNative::start().await;
    let [a, b, c] = fleet(&mock).await;
    let record = login(&a, &mock).await;
    exchange(&a, &b).await;
    exchange(&a, &c).await;
    b.takeover(&record.id, 2).await;
    mock.revoke_all();
    let _ = b.accounts.access.force_refresh(&record.id).await;
    exchange(&b, &a).await;
    exchange(&b, &c).await;
    assert!(!a.ready(&record.id));
    let fresh = client(&mock).login(ProviderFamily::OpenAi, &AccountId::generate(), Default::default(), Arc::new(|_| {}), &CancellationToken::new()).await.unwrap();
    // Reconnect on the current holder creates a new epoch and should recover all nodes.
    b.accounts
        .save(
            ProviderFamily::OpenAi,
            Channel::Subscription,
            "Reconnect".into(),
            SecretSyncScope::Fleet,
            SecretMaterial::OAuth(fresh),
            Some(record.id.clone()),
        )
        .await
        .unwrap();
    exchange(&b, &a).await;
    exchange(&b, &c).await;
    assert!(a.ready(&record.id) && b.ready(&record.id) && c.ready(&record.id));
}

#[tokio::test]
async fn review147_native_revoked_holder_allows_takeover() {
    let mock = MockNative::start().await;
    let [a, b, _c] = fleet(&mock).await;
    let record = login(&a, &mock).await;
    exchange(&a, &b).await;
    let Some(SecretMaterial::OAuth(mut tokens)) =
        b.accounts.vault.get(&record.secret).await.unwrap()
    else {
        panic!("fixture");
    };
    tokens.expires_ms = now_ms() - 1;
    b.accounts
        .vault
        .put(&record.secret, &SecretMaterial::OAuth(tokens))
        .await
        .unwrap();
    b.replica.settings.revoke("a").await.unwrap();
    b.sync.reachability("a", false).await;
    tokio::time::pause();
    tokio::time::advance(Duration::from_millis(TTL_MS as u64 + 1)).await;
    // Keep the elapsed lease interval without auto-advancing HTTP deadlines.
    tokio::time::resume();
    b.sync.tick().await.unwrap();
    assert!(
        b.sync.may_refresh(&record.id),
        "revoked holder cannot accumulate reachability failure and owns lease forever"
    );
    assert_eq!(mock.stats().refreshes, 1);
    assert_eq!(b.head(&record.id).await.version.epoch, 2);
    assert!(
        !b.head(&record.id)
            .await
            .recipients
            .iter()
            .any(|r| r.instance_id == "a")
    );
}

#[tokio::test]
async fn review147_update_to_fleet_publishes_imported_account() {
    let mock = MockNative::start().await;
    let [a, b, _c] = fleet(&mock).await;
    let record = a
        .accounts
        .save(
            ProviderFamily::OpenAi,
            Channel::ApiKey { workspace_id: None },
            "Local".into(),
            SecretSyncScope::ThisMachine,
            SecretMaterial::ApiKey("synthetic-local-key".to_owned().into()),
            None,
        )
        .await
        .unwrap();
    a.sync.tick().await.unwrap();
    a.accounts
        .update(
            &record.id,
            noli_gateway::auth::lifecycle::AccountUpdate {
                sync: Some(SecretSyncScope::Fleet),
                ..Default::default()
            },
        )
        .await
        .unwrap();
    a.sync.tick().await.unwrap();
    exchange(&a, &b).await;
    assert!(b.accounts.accounts.get(&record.id).is_some());
}

#[tokio::test]
async fn review147_same_material_updates_metadata() {
    let mock = MockNative::start().await;
    let [a, b, _c] = fleet(&mock).await;
    let record = login(&a, &mock).await;
    exchange(&a, &b).await;
    a.accounts
        .update(
            &record.id,
            noli_gateway::auth::lifecycle::AccountUpdate {
                label: Some("Renamed".into()),
                ..Default::default()
            },
        )
        .await
        .unwrap();
    a.sync.tick().await.unwrap();
    exchange(&a, &b).await;
    assert_eq!(
        b.accounts.accounts.get(&record.id).unwrap().label,
        "Renamed",
        "unchanged token fingerprint suppresses updated account metadata"
    );
}

#[tokio::test]
async fn review147_scope_to_this_machine_stays_local() {
    let mock = MockNative::start().await;
    let [a, b, _c] = fleet(&mock).await;
    let record = login(&a, &mock).await;
    exchange(&a, &b).await;
    b.accounts
        .update(
            &record.id,
            noli_gateway::auth::lifecycle::AccountUpdate {
                sync: Some(SecretSyncScope::ThisMachine),
                ..Default::default()
            },
        )
        .await
        .unwrap();
    b.accounts.access.force_refresh(&record.id).await.unwrap();
    b.sync.tick().await.unwrap();
    exchange(&b, &a).await;
    assert!(b.accounts.access.access(&record.id).await.is_ok());
    assert_removed(&a, &record).await;
    let id = record.id.to_string();
    b.replica
        .transaction(move |db, membership, _| {
            assert!(sync::head(db, &membership.group, &id)?.is_none());
            Ok(())
        })
        .await
        .unwrap();
}

#[tokio::test]
async fn review147_unpaired_successful_refresh_stays_usable() {
    let mock = MockNative::start().await;
    let a = Node::new("a", &mock);
    let tokens = client(&mock).login(ProviderFamily::OpenAi, &AccountId::generate(), Default::default(), Arc::new(|_| {}), &CancellationToken::new()).await.unwrap();
    let record = a
        .accounts
        .save(
            ProviderFamily::OpenAi,
            Channel::Subscription,
            "Single".into(),
            SecretSyncScope::Fleet,
            SecretMaterial::OAuth(tokens),
            None,
        )
        .await
        .unwrap();
    assert!(a.sync.may_refresh(&record.id));
    a.accounts.access.force_refresh(&record.id).await.unwrap();
    assert!(a.ready(&record.id));
    assert_eq!(mock.stats().refreshes, 1);
}

#[tokio::test]
async fn review147_replication_failure_preserves_local_rejection() {
    let mock = MockNative::start().await;
    let [a, _b, _c] = fleet(&mock).await;
    let record = login(&a, &mock).await;
    let refresh_calls = mock.stats().refresh_calls;
    let generation = a.accounts.access.generation(&record.id);
    a.replica.cancel.cancel();
    mock.revoke_all();
    assert!(a.accounts.access.force_refresh(&record.id).await.is_err());
    assert_eq!(mock.stats().refresh_calls, refresh_calls + 1, "the native client must actually reject the dispatched refresh");
    assert_eq!(mock.stats().refreshes, 0);
    assert_eq!(a.accounts.access.generation(&record.id), generation);
    assert!(matches!(
        a.accounts.accounts.get(&record.id).unwrap().state,
        AccountState::NeedsSignIn { .. }
    ));
}

#[tokio::test]
async fn review147_replication_failure_before_refresh_dispatch_preserves_ready() {
    let mock = MockNative::start().await;
    let [a, _b, _c] = fleet(&mock).await;
    let record = login(&a, &mock).await;
    {
        let _guard = a.accounts.access.lock_account(&record.id).await;
        let Some(SecretMaterial::OAuth(mut tokens)) = a.accounts.vault.get(&record.secret).await.unwrap() else {
            panic!("OAuth fixture");
        };
        // An expired grant needs a canonical read before native renewal. Its
        // replication failure is not evidence that the native client rejected it.
        tokens.expires_ms = now_ms() - 1;
        a.accounts.vault.put(&record.secret, &SecretMaterial::OAuth(tokens)).await.unwrap();
        a.accounts.access.replaced(&record.id);
    }
    let refresh_calls = mock.stats().refresh_calls;
    let generation = a.accounts.access.generation(&record.id);
    a.replica.cancel.cancel();
    mock.revoke_all();
    assert!(a.accounts.access.force_refresh(&record.id).await.is_err());
    assert_eq!(mock.stats().refresh_calls, refresh_calls, "failed preflight must not dispatch native renewal");
    assert_eq!(mock.stats().refreshes, 0);
    assert_eq!(a.accounts.access.generation(&record.id), generation);
    assert_eq!(a.accounts.accounts.get(&record.id).unwrap().state, AccountState::Ready);
}

#[tokio::test]
async fn review147_tick_observes_revoked_holder_without_transport_attempts() {
    let mock = MockNative::start().await;
    let [a, b, _c] = fleet(&mock).await;
    let record = login(&a, &mock).await;
    exchange(&a, &b).await;
    b.replica.settings.revoke("a").await.unwrap();
    b.sync.tick().await.unwrap();
    assert!(!b.sync.may_refresh(&record.id));
    let Some(SecretMaterial::OAuth(mut tokens)) =
        b.accounts.vault.get(&record.secret).await.unwrap()
    else {
        panic!("fixture");
    };
    tokens.expires_ms = now_ms() - 1;
    b.accounts
        .vault
        .put(&record.secret, &SecretMaterial::OAuth(tokens))
        .await
        .unwrap();
    tokio::time::pause();
    tokio::time::advance(Duration::from_millis(TTL_MS as u64 + 1)).await;
    // The takeover tick refreshes over real loopback I/O.
    tokio::time::resume();
    b.sync.tick().await.unwrap();
    assert!(b.sync.may_refresh(&record.id));
    assert_eq!(mock.stats().refreshes, 1);
}

#[tokio::test]
async fn review147_v2_excluded_recipient_does_not_republish_key_each_tick() {
    let mock = MockNative::start().await;
    let [a, b, c] = fleet(&mock).await;
    let record = login(&a, &mock).await;
    exchange(&a, &b).await;
    exchange(&a, &c).await;
    a.replica
        .set_grants(
            "b".into(),
            vec![noli_ui_api::gateway::GatewayDomain::Secrets],
            false,
        )
        .await
        .unwrap();
    exchange(&a, &c).await;
    exchange(&c, &b).await;
    let count = || async {
        b.replica
            .transaction(|db, membership, _| {
                assert!(!noli_gateway::secrets_sync::recipients(db, membership)?
                    .contains_key(&membership.local_author));
                Ok(db.query_row(
                    "SELECT count(*) FROM replica_ops WHERE group_id=?1 AND author=?2 AND domain=?3 AND key='key.b'",
                    rusqlite::params![membership.group, membership.local_author, Domain::Secrets.as_str()],
                    |row| row.get::<_, i64>(0),
                )?)
            })
            .await
            .unwrap()
    };
    let before = count().await;
    assert_eq!(before, 1, "fixture publishes the initial signed key once");
    for _ in 0..5 {
        b.sync.tick().await.unwrap();
    }
    assert_eq!(
        count().await,
        before,
        "excluded local recipient must not append a signed key every tick"
    );
    assert_reconnect_required(&b, &record).await;
}
