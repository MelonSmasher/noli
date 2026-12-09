#![allow(clippy::unwrap_used, clippy::expect_used)]
use super::super::auth::tests::support;
use super::super::{
    auth_store::StoredAccountSettings, secrets_sync::SecretSync, vault::SecretStoreVault,
};
use super::*;
use noli_gateway::accounts::{AccountRecord, AccountState, SecretSyncScope};
use noli_gateway::auth::lifecycle::{AccountManager, now_ms};
use noli_gateway::auth::refresh::RefreshAccessProvider;
use noli_gateway::auth::{AccessProvider, RefreshGate, SecretMaterial};
use noli_gateway::ids::{AccountId, MachineId};
use noli_gateway::provider::{Channel, ProviderFamily};
use noli_gateway::secrets_sync::{
    self as sync, SecretOp,
    lease::{Lease, TTL_MS},
};
use support::auth_client::{MockNative, client};
use noli_gateway::auth::native::NativeCredentialClient;

#[path = "review147_repros.rs"]
mod review147_repros;

#[path = "review138b_probes.rs"]
mod review138b_probes;

#[path = "review138c_probes.rs"]
mod review138c_probes;

struct Node {
    dir: tempfile::TempDir,
    replica: Arc<ReplicaService>,
    sync: Arc<SecretSync>,
    accounts: Arc<AccountManager>,
    /// SecretStore reads made through this node's vault.
    vault_reads: Arc<std::sync::atomic::AtomicUsize>,
    vault_delete_failure: Arc<std::sync::atomic::AtomicBool>,
}
/// Counts SecretStore reads, so idle paths can assert they touch no secrets.
#[derive(Debug)]
struct CountingStore {
    inner: crate::secrets::FileStore,
    reads: Arc<std::sync::atomic::AtomicUsize>,
    delete_failure: Arc<std::sync::atomic::AtomicBool>,
}
impl crate::secrets::SecretStore for CountingStore {
    fn get(&self, key: &str) -> std::result::Result<Option<String>, crate::secrets::SecretError> {
        self.reads.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        self.inner.get(key)
    }
    fn set(&self, key: &str, value: &str) -> std::result::Result<(), crate::secrets::SecretError> {
        self.inner.set(key, value)
    }
    fn compare_exchange(&self, key: &str, expected: Option<&str>, replacement: Option<&str>) -> std::result::Result<bool, crate::secrets::SecretError> {
        if self.delete_failure.load(std::sync::atomic::Ordering::Acquire)
            && replacement.is_none_or(|value| serde_json::from_str::<serde_json::Value>(value)
                .ok().is_some_and(|record| record.get("material").is_some_and(serde_json::Value::is_null)))
        {
            return Err(crate::secrets::SecretError("synthetic vault cleanup failure".into()));
        }
        self.inner.compare_exchange(key, expected, replacement)
    }
    fn delete(&self, key: &str) -> std::result::Result<(), crate::secrets::SecretError> {
        if self.delete_failure.load(std::sync::atomic::Ordering::Acquire) {
            return Err(crate::secrets::SecretError("synthetic vault cleanup failure".into()));
        }
        self.inner.delete(key)
    }
    fn info(&self) -> noli_ui_api::SecretStoreInfo {
        self.inner.info()
    }
}
impl Node {
    fn new(id: &str, mock: &MockNative) -> Self {
        Self::open(tempfile::tempdir().unwrap(), id, mock)
    }
    fn open(dir: tempfile::TempDir, id: &str, mock: &MockNative) -> Self {
        let store = Arc::new(GatewayStore::open(dir.path()).unwrap());
        let settings = Arc::new(NativeSettingsStore::open(dir.path(), id.into()).unwrap());
        let replica = Arc::new(ReplicaService::new(
            store.clone(),
            settings,
            CancellationToken::new(),
            Weak::new(),
        ));
        let vault_reads = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let vault_delete_failure = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let vault = Arc::new(SecretStoreVault::new(Arc::new(CountingStore {
            inner: crate::secrets::FileStore::new(dir.path().join("secrets.json")),
            reads: vault_reads.clone(),
            delete_failure: vault_delete_failure.clone(),
        })));
        let access = Arc::new(RefreshAccessProvider::new(
            store.clone(),
            vault.clone(),
            client(mock),
            Arc::new(noli_gateway::auth::refresh::AlwaysRefreshGate),
        ));
        let replica_slot = Arc::new(std::sync::OnceLock::new());
        replica_slot.set(replica.clone()).unwrap();
        let accounts = Arc::new(AccountManager {
            accounts: store.clone(),
            vault: vault.clone(),
            settings: Arc::new(StoredAccountSettings {
                store,
                replica: replica_slot,
                machine: MachineId::new(id),
            }),
            access,
            origin: MachineId::new(id),
        });
        accounts.access.set_settings(accounts.settings.clone());
        let sync = Arc::new(SecretSync::new(
            Arc::downgrade(&replica),
            accounts.clone(),
            vault,
        ));
        accounts.access.set_gate(sync.clone());
        replica.secrets.set(sync.clone()).unwrap();
        Self {
            dir,
            replica,
            sync,
            accounts,
            vault_reads,
            vault_delete_failure,
        }
    }
    async fn authorize(&self, peer: &Self) {
        let id = peer.accounts.origin.to_string();
        self.replica
            .settings
            .authorize(
                id.clone(),
                peer.replica.settings.identity().await.unwrap(),
                "fleet".into(),
                id.clone(),
                true,
            )
            .await
            .unwrap();
        self.replica.heard_from(&id).await;
    }
    async fn head(&self, id: &AccountId) -> sync::seal::SecretEnvelope {
        let id = id.to_string();
        self.replica
            .transaction(move |db, membership, _| {
                Ok(sync::head(db, &membership.group, &id)?.unwrap())
            })
            .await
            .unwrap()
    }
    async fn takeover(&self, id: &AccountId, epoch: u64) {
        let holder = self.accounts.origin.to_string();
        let lease = Lease {
            account_id: id.to_string(),
            holder,
            epoch,
            granted_ms: now_ms(),
            ttl_ms: TTL_MS,
        };
        let op = SecretOp::Lease(lease);
        self.replica
            .append(Domain::Secrets, op.key(), serde_json::to_value(op).unwrap())
            .await
            .unwrap();
        self.sync.observe_leases().await.unwrap();
    }
    fn ready(&self, id: &AccountId) -> bool {
        matches!(
            self.accounts.accounts.get(id).unwrap().state,
            AccountState::Ready
        )
    }
}
async fn exchange(a: &Node, b: &Node) {
    for turn in 0..3 {
        let payload = if turn == 0 {
            a.replica
                .handshake(b.accounts.origin.to_string())
                .await
                .unwrap()
        } else {
            a.replica
                .outgoing(b.accounts.origin.to_string())
                .await
                .unwrap()
        };
        let response = b
            .replica
            .exchange(
                a.accounts.origin.to_string(),
                GatewaySyncPayload(serde_json::to_value(payload).unwrap()),
            )
            .await
            .unwrap();
        a.replica
            .receive(
                b.accounts.origin.to_string(),
                serde_json::from_value(response.0).unwrap(),
            )
            .await
            .unwrap();
    }
    a.replica.apply_pending().await.unwrap();
    b.replica.apply_pending().await.unwrap();
}
async fn fleet(mock: &MockNative) -> [Node; 3] {
    let nodes = [
        Node::new("a", mock),
        Node::new("b", mock),
        Node::new("c", mock),
    ];
    for node in &nodes {
        for peer in &nodes {
            if node.accounts.origin != peer.accounts.origin {
                node.authorize(peer).await;
            }
        }
        node.sync.tick().await.unwrap();
    }
    exchange(&nodes[0], &nodes[1]).await;
    exchange(&nodes[0], &nodes[2]).await;
    exchange(&nodes[1], &nodes[2]).await;
    nodes
}
async fn login(node: &Node, mock: &MockNative) -> AccountRecord {
    let tokens = client(mock).login(ProviderFamily::OpenAi, &AccountId::generate(), Default::default(), Arc::new(|_| {}), &CancellationToken::new()).await.unwrap();
    let record = node
        .accounts
        .save(
            ProviderFamily::OpenAi,
            Channel::Subscription,
            "Personal".into(),
            SecretSyncScope::Fleet,
            SecretMaterial::OAuth(tokens),
            None,
        )
        .await
        .unwrap();
    node.sync.tick().await.unwrap();
    record
}

#[tokio::test]
async fn credential_scope_save_after_group_change_initializes_current_recipients() {
    let mock = MockNative::start().await;
    let a = Node::new("a", &mock);
    let b = Node::new("b", &mock);
    let record = a.accounts.save(
        ProviderFamily::OpenAi,
        Channel::ApiKey { workspace_id: None },
        "Private before pairing".into(),
        SecretSyncScope::ThisMachine,
        SecretMaterial::ApiKey("group-change-fixture".to_owned().into()),
        None,
    ).await.unwrap();
    let (published, resume) = a.sync.pause_after_key_publication_for_test();
    let maintenance = a.sync.clone();
    let pass = tokio::spawn(async move { maintenance.tick().await });
    let deadline = std::time::Duration::from_secs(10);
    tokio::time::timeout(deadline, published).await.unwrap().unwrap();
    let (old_group, old_recipients) = a.replica.read_membership(|db, membership| {
        Ok((membership.group.clone(), sync::recipients(db, membership)?))
    }).await.unwrap();
    assert!(old_recipients.contains_key("a"));

    // Pair after the pass published the solo-group key, before it opens
    // admission. No maintenance pass has published a key in the fleet group.
    a.authorize(&b).await;
    let (group, recipients) = a.replica.read_membership(|db, membership| {
        Ok((membership.group.clone(), sync::recipients(db, membership)?))
    }).await.unwrap();
    assert_ne!(group, old_group);
    assert_eq!(group, "fleet");
    assert!(recipients.is_empty());
    resume.send(()).unwrap();
    tokio::time::timeout(deadline, pass).await.unwrap().unwrap().unwrap();
    let _maintenance = a.sync.hold_maintenance_for_test().await;

    let updated = tokio::time::timeout(deadline, a.accounts.update(
        &record.id,
        noli_gateway::auth::lifecycle::AccountUpdate {
            sync: Some(SecretSyncScope::Fleet),
            ..Default::default()
        },
    )).await.unwrap().expect("scope save must initialize recipients for the current group");
    assert_eq!(updated.sync, SecretSyncScope::Fleet);
    let id = record.id.to_string();
    let (public, envelope) = a.replica.read_membership(move |db, membership| {
        assert_eq!(membership.group, "fleet");
        let recipients = sync::recipients(db, membership)?;
        Ok((*recipients.get("a").unwrap(), sync::head(db, &membership.group, &id)?.unwrap()))
    }).await.unwrap();
    assert_eq!(envelope.recipients.len(), 1);
    assert_eq!(envelope.recipients[0].instance_id, "a");
    let path = a.dir.path().join("secrets.json");
    let key = tokio::task::spawn_blocking(move || {
        SecretStoreVault::new(Arc::new(crate::secrets::FileStore::new(path))).machine_key().unwrap()
    }).await.unwrap();
    assert_eq!(public, key.public());
    let opened = sync::seal::unseal::<crate::forge_accounts::ForgeSyncPayload>("fleet", "a", &key, &envelope).unwrap();
    assert!(matches!(opened, sync::seal::OpenedSecret::Inference { material: SecretMaterial::ApiKey(value), .. } if value.as_str() == "group-change-fixture"));

    a.accounts.save(
        ProviderFamily::OpenAi,
        Channel::ApiKey { workspace_id: None },
        "Second fleet credential".into(),
        SecretSyncScope::Fleet,
        SecretMaterial::ApiKey("second-group-change-fixture".to_owned().into()),
        None,
    ).await.unwrap();
    let keys = a.replica.read_membership(move |db, membership| {
        let mut query = db.prepare(
            "EXPLAIN QUERY PLAN SELECT EXISTS(SELECT 1 FROM secret_sync_keys WHERE group_id=?1 AND author=?2 AND public_key=?3)",
        )?;
        let plan = query.query_map(
            rusqlite::params![membership.group, membership.local_author, public.as_slice()],
            |row| row.get::<_, String>(3),
        )?.collect::<std::result::Result<Vec<_>, _>>()?;
        assert!(plan.iter().any(|step| step.contains("SEARCH secret_sync_keys USING INDEX") && step.contains("group_id=? AND author=?")), "readiness must use the group/author index: {plan:?}");
        let value = SecretOp::Key { instance_id: membership.local_author.clone(), public_key: public };
        Ok(db.query_row(
            "SELECT COUNT(*) FROM replica_ops WHERE group_id=?1 AND author=?2 AND domain=?3 AND key=?4",
            rusqlite::params![membership.group, membership.local_author, Domain::Secrets.as_str(), value.key()],
            |row| row.get::<_, u64>(0),
        )?)
    }).await.unwrap();
    assert_eq!(keys, 1, "subsequent saves must not republish an unchanged group key");
}

#[tokio::test]
async fn oauth_login_scope_publishes_immediately_and_reconnect_preserves_scope() {
    let mock = MockNative::start().await;
    let [a, b] = pair(&mock).await;
    for scope in [SecretSyncScope::ThisMachine, SecretSyncScope::Fleet] {
        let material = SecretMaterial::OAuth(noli_gateway::auth::OAuthTokenSet { scopes: Default::default(), access: "oauth-scope-fixture-access".to_owned().into(),
        refresh: Some("oauth-scope-fixture-refresh".to_owned().into()),
        expires_ms: i64::MAX,
        id_token: None,
        extra: Default::default(), });
        let cancel = CancellationToken::new();
        let (record, _) = a.accounts.save_login(ProviderFamily::OpenAi, Channel::Subscription,
            "Scoped login".into(), scope, material.clone(), None, &cancel).await.unwrap().unwrap();
        // No sync tick, access, or refresh is needed to publish a new fleet credential.
        exchange(&a, &b).await;
        assert_eq!(b.accounts.accounts.get(&record.id).is_some(), scope == SecretSyncScope::Fleet);
        if scope == SecretSyncScope::Fleet {
            assert!(matches!(b.accounts.vault.get(&record.secret).await.unwrap(), Some(SecretMaterial::OAuth(_))));
        }
        let requested = if scope == SecretSyncScope::Fleet { SecretSyncScope::ThisMachine } else { SecretSyncScope::Fleet };
        let (reconnected, _) = a.accounts.save_login(ProviderFamily::OpenAi, Channel::Subscription,
            "Reconnected login".into(), requested, material, Some(record.id.clone()), &cancel).await.unwrap().unwrap();
        assert_eq!(reconnected.sync, scope);
        exchange(&a, &b).await;
        assert_eq!(b.accounts.accounts.get(&record.id).is_some(), scope == SecretSyncScope::Fleet);
    }
}

#[tokio::test]
async fn idle_secret_maintenance_runs_no_writer_jobs_or_vault_reads_until_work_is_due() {
    use std::sync::atomic::Ordering;
    let mock = MockNative::start().await;
    let [a, b] = pair(&mock).await;
    login(&a, &mock).await;
    exchange(&a, &b).await;
    for node in [&a, &b] {
        // A settled pass leaves no retry, pending revocation or due takeover.
        node.sync.tick().await.unwrap();
        node.replica.db_jobs.store(0, Ordering::Relaxed);
        node.vault_reads.store(0, Ordering::Relaxed);
        // One idle minute of 10 s replica ticks.
        for _ in 0..6 {
            node.replica.maintain(false).await;
        }
        assert_eq!(node.replica.db_jobs.load(Ordering::Relaxed), 0, "idle ticks open no replica writer jobs");
        assert_eq!(node.vault_reads.load(Ordering::Relaxed), 0, "idle ticks read no credentials");
        // Each idle tick used to run this full pass.
        node.sync.tick().await.unwrap();
        assert!(node.replica.db_jobs.load(Ordering::Relaxed) > 0);
        assert!(node.vault_reads.load(Ordering::Relaxed) > 0);
        // A failed entry point re-arms exactly one retry pass.
        node.sync.retry.store(true, Ordering::Release);
        node.replica.db_jobs.store(0, Ordering::Relaxed);
        node.replica.maintain(false).await;
        assert!(node.replica.db_jobs.load(Ordering::Relaxed) > 0, "a pending retry runs on the next idle tick");
        node.replica.db_jobs.store(0, Ordering::Relaxed);
        node.replica.maintain(false).await;
        assert_eq!(node.replica.db_jobs.load(Ordering::Relaxed), 0, "a successful retry leaves the next tick idle");
        // A remote lease holder unreachable past the TTL is not due until its
        // token is within the pull window; idle ticks sleep until then.
        let lapsed = "0190f0f0-0000-7000-8000-00000000abcd";
        node.sync.lapsed_remote_lease_for_test(lapsed, "lapsed-holder", now_ms() + 3_600_000);
        assert!(!node.sync.idle_due(), "an unexpired remote token is not due for takeover");
        node.replica.maintain(false).await;
        assert_eq!(node.replica.db_jobs.load(Ordering::Relaxed), 0, "a lapsed lease with a valid token keeps idle ticks idle");
        node.sync.lapsed_remote_lease_for_test(lapsed, "lapsed-holder", now_ms() + 60_000);
        assert!(node.sync.idle_due(), "a remote token inside the pull window is due for takeover");
    }
}

#[tokio::test]
async fn removed_plan_credentials_cannot_enter_local_or_fleet_storage() {
    let mock = MockNative::start().await;
    let [a, b] = pair(&mock).await;
    for family in [ProviderFamily::OpenCodeGo, ProviderFamily::Cursor, ProviderFamily::Devin, ProviderFamily::Meta] {
        for channel in [Channel::ApiKey { workspace_id: None }, Channel::Subscription] {
            let material = if channel == Channel::Subscription { SecretMaterial::OAuth(mock.tokens(ProviderFamily::OpenAi)) }
                else { SecretMaterial::ApiKey("synthetic-plan-key".to_owned().into()) };
            assert!(matches!(a.accounts.save(family, channel, "Removed plan".into(), SecretSyncScope::Fleet, material, None).await,
                Err(noli_gateway::auth::lifecycle::AccountError::Invalid)));
        }
    }
    exchange(&a, &b).await;
    assert!(a.accounts.accounts.list().is_empty());
    assert!(b.accounts.accounts.list().is_empty());
    assert_eq!(mock.stats().refresh_calls, 0);
    for family in [ProviderFamily::OpenCode, ProviderFamily::Kimi] {
        let record = a.accounts.save(family, Channel::ApiKey { workspace_id: None }, "Metered API".into(), SecretSyncScope::Fleet,
            SecretMaterial::ApiKey("synthetic-metered-key".to_owned().into()), None).await.unwrap();
        a.sync.tick().await.unwrap();
        exchange(&a, &b).await;
        let remote = b.accounts.accounts.get(&record.id).unwrap();
        assert_eq!(remote.channel, Channel::ApiKey { workspace_id: None });
        assert_eq!(remote.family, family);
        assert!(b.ready(&record.id));
        assert!(b.accounts.access.access(&record.id).await.is_ok());
        a.accounts.update(&record.id, noli_gateway::auth::lifecycle::AccountUpdate { sync: Some(SecretSyncScope::ThisMachine), ..Default::default() }).await.unwrap();
        exchange(&a, &b).await;
        assert!(b.accounts.vault.get(&remote.secret).await.unwrap().is_none());
    }
}

#[tokio::test]
async fn security_withdraw_cannot_target_never_published_machine_account() {
    for retain_local in [false, true] {
        let mock = MockNative::start().await;
        let [a, b] = pair(&mock).await;
        let record = a
            .accounts
            .save(
                ProviderFamily::OpenAi,
                Channel::ApiKey { workspace_id: None },
                "Private".into(),
                SecretSyncScope::ThisMachine,
                SecretMaterial::ApiKey("synthetic-private-account".to_owned().into()),
                None,
            )
            .await
            .unwrap();
        let operation = SecretOp::Withdraw {
            account_id: record.id.to_string(),
            version: sync::seal::Version {
                epoch: 2,
                sequence: 1,
            },
            retain_local,
            generation: Some(noli_gateway::replica::OpId {
                author: "a".into(),
                seq: 9999,
            }),
        };
        b.replica
            .append(
                Domain::Secrets,
                operation.key(),
                serde_json::to_value(operation).unwrap(),
            )
            .await
            .unwrap();
        exchange(&b, &a).await;
        assert!(
            a.accounts.accounts.get(&record.id).is_some(),
            "remote withdrawal erased local-only account"
        );
        assert!(
            a.accounts
                .vault
                .get(&record.secret)
                .await
                .unwrap()
                .is_some()
        );
        assert!(a.accounts.access.access(&record.id).await.is_ok());
        let id = record.id.to_string();
        a.replica
            .transaction(move |db, membership, _| {
                assert!(
                    sync::withdrawal(db, &membership.group, &id)?.is_none(),
                    "forged barrier persisted"
                );
                Ok(())
            })
            .await
            .unwrap();
    }
}

#[tokio::test]
async fn security_withdraw_membership_is_bound_to_current_generation() {
    let mock = MockNative::start().await;
    let [a, b, c] = fleet(&mock).await;
    let record = login(&a, &mock).await;
    exchange(&a, &b).await;
    exchange(&a, &c).await;
    let id = record.id.to_string();
    let old = a
        .replica
        .transaction(move |db, membership, _| {
            Ok(sync::head_id(db, &membership.group, &id)?.unwrap())
        })
        .await
        .unwrap();
    a.accounts.access.force_refresh(&record.id).await.unwrap();
    exchange(&a, &b).await;
    exchange(&a, &c).await;
    let value = SecretOp::Withdraw {
        account_id: record.id.to_string(),
        version: sync::seal::Version {
            epoch: 50,
            sequence: 1,
        },
        generation: Some(old),
        retain_local: false,
    };
    b.replica
        .append(
            Domain::Secrets,
            value.key(),
            serde_json::to_value(value).unwrap(),
        )
        .await
        .unwrap();
    exchange(&b, &c).await;
    assert!(
        c.accounts.access.access(&record.id).await.is_ok(),
        "old generation removed newer credential"
    );
    // A new head excludes B but B remains authorized for the Secrets domain.
    let material = a.accounts.vault.get(&record.secret).await.unwrap().unwrap();
    let row = record.clone();
    let current = a
        .replica
        .transaction(move |db, membership, signer| {
            let previous = sync::head(db, &membership.group, row.id.as_str())?.unwrap();
            let mut recipients = sync::recipients(db, membership)?;
            recipients.remove("b");
            let envelope = sync::seal::seal(
                &membership.group,
                &membership.local_author,
                sync::seal::Version {
                    epoch: previous.version.epoch,
                    sequence: previous.version.sequence + 1,
                },
                sync::seal::SecretPayload::<()>::Inference { account: &row, material: &material },
                &recipients,
            )
            .unwrap();
            let value = SecretOp::Envelope(envelope);
            let op = journal::append(
                db,
                membership,
                signer,
                Domain::Secrets,
                value.key(),
                serde_json::to_value(value).unwrap(),
                now_ms(),
            )?;
            journal::apply_with(db, membership, &op.id, sync::apply)?;
            Ok(op.id)
        })
        .await
        .unwrap();
    receive_only(&c, &a).await;
    receive_only(&b, &a).await;
    let value = SecretOp::Withdraw {
        account_id: record.id.to_string(),
        version: sync::seal::Version {
            epoch: 51,
            sequence: 1,
        },
        generation: Some(current),
        retain_local: false,
    };
    b.replica
        .append(
            Domain::Secrets,
            value.key(),
            serde_json::to_value(value).unwrap(),
        )
        .await
        .unwrap();
    receive_only(&c, &b).await;
    c.sync.tick().await.unwrap();
    assert!(
        c.accounts.access.access(&record.id).await.is_ok(),
        "nonrecipient removed current credential"
    );
}

#[tokio::test]
async fn security_forged_fleet_projection_cannot_erase_private_vault_generation() {
    let mock = MockNative::start().await;
    let [a, b] = pair(&mock).await;
    let record = a
        .accounts
        .save(
            ProviderFamily::OpenAi,
            Channel::ApiKey { workspace_id: None },
            "Private".into(),
            SecretSyncScope::ThisMachine,
            SecretMaterial::ApiKey("synthetic-private".to_owned().into()),
            None,
        )
        .await
        .unwrap();
    let mut forged = record.clone();
    forged.sync = SecretSyncScope::Fleet;
    b.replica
        .transaction(move |db, membership, signer| {
            let value =
                SecretOp::Lease(Lease::initial(forged.id.to_string(), "b".into(), now_ms()));
            let op = journal::append(
                db,
                membership,
                signer,
                Domain::Secrets,
                value.key(),
                serde_json::to_value(value).unwrap(),
                now_ms(),
            )?;
            journal::apply_with(db, membership, &op.id, sync::apply)?;
            let envelope = sync::seal::seal(
                &membership.group,
                &membership.local_author,
                sync::seal::Version {
                    epoch: 1,
                    sequence: 1,
                },
                sync::seal::SecretPayload::<()>::Inference { account: &forged, material: &SecretMaterial::ApiKey("synthetic-forged".to_owned().into()) },
                &sync::recipients(db, membership)?,
            )
            .unwrap();
            let value = SecretOp::Envelope(envelope);
            let op = journal::append(
                db,
                membership,
                signer,
                Domain::Secrets,
                value.key(),
                serde_json::to_value(value).unwrap(),
                now_ms(),
            )?;
            journal::apply_with(db, membership, &op.id, sync::apply)?;
            let value = SecretOp::Withdraw {
                account_id: forged.id.to_string(),
                version: sync::seal::Version {
                    epoch: 2,
                    sequence: 1,
                },
                generation: Some(op.id),
                retain_local: false,
            };
            let op = journal::append(
                db,
                membership,
                signer,
                Domain::Secrets,
                value.key(),
                serde_json::to_value(value).unwrap(),
                now_ms(),
            )?;
            journal::apply_with(db, membership, &op.id, sync::apply)?;
            Ok(())
        })
        .await
        .unwrap();
    exchange(&b, &a).await;
    assert_eq!(
        a.accounts.accounts.get(&record.id).unwrap().sync,
        SecretSyncScope::ThisMachine
    );
    assert!(
        matches!(a.accounts.vault.get(&record.secret).await.unwrap(), Some(SecretMaterial::ApiKey(value)) if value.as_str() == "synthetic-private")
    );
    assert!(a.accounts.access.access(&record.id).await.is_ok());
    assert!(a.sync.may_refresh(&record.id));
}

#[tokio::test]
async fn security_only_retaining_author_can_reenable_withdrawn_scope() {
    let mock = MockNative::start().await;
    let [a, b, c] = fleet(&mock).await;
    let record = login(&a, &mock).await;
    exchange(&a, &b).await;
    exchange(&a, &c).await;
    let retained = b.accounts.vault.get(&record.secret).await.unwrap().unwrap();
    a.accounts
        .update(
            &record.id,
            noli_gateway::auth::lifecycle::AccountUpdate {
                sync: Some(SecretSyncScope::ThisMachine),
                ..Default::default()
            },
        )
        .await
        .unwrap();
    exchange(&a, &b).await;
    exchange(&a, &c).await;
    assert_removed(&c, &record).await;
    let forged = record.clone();
    b.replica
        .transaction(move |db, membership, signer| {
            let lease = SecretOp::Lease(Lease {
                epoch: 50,
                ..Lease::initial(forged.id.to_string(), "b".into(), now_ms())
            });
            let envelope = sync::seal::seal(
                &membership.group,
                &membership.local_author,
                sync::seal::Version {
                    epoch: 50,
                    sequence: 1,
                },
                sync::seal::SecretPayload::<()>::Inference { account: &forged, material: &retained },
                &sync::recipients(db, membership)?,
            )
            .unwrap();
            for value in [lease, SecretOp::Envelope(envelope)] {
                let op = journal::append(
                    db,
                    membership,
                    signer,
                    Domain::Secrets,
                    value.key(),
                    serde_json::to_value(value).unwrap(),
                    now_ms(),
                )?;
                journal::apply_with(db, membership, &op.id, sync::apply)?;
            }
            Ok(())
        })
        .await
        .unwrap();
    exchange(&b, &c).await;
    assert_removed(&c, &record).await;
    exchange(&b, &a).await;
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
    exchange(&a, &b).await;
    exchange(&a, &c).await;
    assert!(c.accounts.access.access(&record.id).await.is_ok());
    let epoch = a.head(&record.id).await.version.epoch;
    b.takeover(&record.id, epoch + 1).await;
    b.accounts.access.force_refresh(&record.id).await.unwrap();
    exchange(&b, &c).await;
    assert_eq!(c.head(&record.id).await.author, "b");
}

#[tokio::test]
async fn security_revoked_withdrawal_author_cannot_poison_later_installs() {
    let mock = MockNative::start().await;
    let [a, b, c] = fleet(&mock).await;
    let removed = login(&a, &mock).await;
    exchange(&a, &b).await;
    a.accounts.remove(&removed.id, true).await.unwrap();
    receive_only(&b, &a).await;
    b.replica.settings.revoke("a").await.unwrap();
    let b = restart(b, &mock);
    for label in ["first", "second"] {
        let added = c
            .accounts
            .save(
                ProviderFamily::OpenAi,
                Channel::ApiKey { workspace_id: None },
                label.into(),
                SecretSyncScope::Fleet,
                SecretMaterial::ApiKey("synthetic-independent-account".to_owned().into()),
                None,
            )
            .await
            .unwrap();
        receive_only(&b, &c).await;
        b.sync.tick().await.unwrap();
        assert!(b.accounts.accounts.get(&added.id).is_some());
        assert_removed(&b, &removed).await;
    }
    let b = restart(b, &mock);
    b.sync.tick().await.unwrap();
    assert_removed(&b, &removed).await;
}

async fn pair(mock: &MockNative) -> [Node; 2] {
    let a = Node::new("a", mock);
    let b = Node::new("b", mock);
    a.authorize(&b).await;
    b.authorize(&a).await;
    a.sync.tick().await.unwrap();
    b.sync.tick().await.unwrap();
    exchange(&a, &b).await;
    [a, b]
}

async fn assert_removed(node: &Node, record: &AccountRecord) {
    assert!(
        node.accounts.accounts.get(&record.id).is_none(),
        "account projection remains"
    );
    assert!(
        node.accounts
            .vault
            .get(&record.secret)
            .await
            .unwrap()
            .is_none(),
        "vault material remains"
    );
    assert!(!node.sync.may_refresh(&record.id));
    assert!(node.accounts.access.access(&record.id).await.is_err());
}

async fn assert_reconnect_required(node: &Node, record: &AccountRecord) {
    let retained = node.accounts.accounts.get(&record.id).expect("revocation keeps the reconnectable account");
    assert_eq!(retained.origin, record.origin);
    assert_eq!(retained.state, AccountState::Error { code: "credential_replacement_required".into() });
    assert!(node.accounts.vault.get(&record.secret).await.unwrap().is_none(), "vault material remains");
    assert!(!node.sync.may_refresh(&record.id));
    assert!(node.accounts.access.access(&record.id).await.is_err());
}

async fn replay_envelope(node: &Node, envelope: sync::seal::SecretEnvelope) {
    let op = SecretOp::Envelope(envelope);
    node.replica
        .append(Domain::Secrets, op.key(), serde_json::to_value(op).unwrap())
        .await
        .unwrap();
}

fn restart(node: Node, mock: &MockNative) -> Node {
    let Node {
        dir,
        replica,
        sync,
        accounts,
        ..
    } = node;
    let id = accounts.origin.to_string();
    drop(sync);
    drop(accounts);
    drop(replica);
    Node::open(dir, &id, mock)
}

async fn signed_by(node: &Node, author: &str) -> i64 {
    let author = author.to_owned();
    node.replica.transaction(move |db, _, _| {
        Ok(db.query_row("SELECT count(*) FROM replica_ops WHERE author=?1", [author], |row| row.get(0))?)
    }).await.unwrap()
}

/// A machine whose gateway database was lost keeps its native identity,
/// membership and vault. Every exchange first prepares membership, which
/// publishes this machine's secret grants: that publication must wait for the
/// journal's own history, never fail the receive that brings it back.
#[tokio::test]
async fn lost_gateway_journal_recovers_through_membership_preparation() {
    let mock = MockNative::start().await;
    let [a, b] = pair(&mock).await;
    exchange(&b, &a).await;
    let author = a.replica.settings.identity().await.unwrap().instance_id;
    let held = signed_by(&b, &author).await;
    assert!(held > 0, "B holds A's signed key and grants");
    let Node { dir, replica, sync, accounts, .. } = a;
    drop((sync, accounts, replica));
    std::fs::remove_dir_all(dir.path().join("gateway")).unwrap();
    let a = Node::open(dir, "a", &mock);
    exchange(&a, &b).await;
    assert_eq!(signed_by(&a, &author).await, held, "A took its own history back");
    // Its key and grants came back with it: nothing is signed over them.
    a.sync.tick().await.unwrap();
    exchange(&a, &b).await;
    assert_eq!(signed_by(&b, &author).await, held);
}

async fn receive_only(receiver: &Node, sender: &Node) {
    for turn in 0..3 {
        let peer = sender.accounts.origin.to_string();
        let outgoing = if turn == 0 {
            receiver.replica.handshake(peer.clone()).await.unwrap()
        } else {
            receiver.replica.outgoing(peer.clone()).await.unwrap()
        };
        let response = sender
            .replica
            .exchange(
                receiver.accounts.origin.to_string(),
                GatewaySyncPayload(serde_json::to_value(outgoing).unwrap()),
            )
            .await
            .unwrap();
        receiver
            .replica
            .receive(peer, serde_json::from_value(response.0).unwrap())
            .await
            .unwrap();
    }
}

#[tokio::test]
async fn scope_withdrawal_fences_inflight_peer_refresh_before_projection() {
    let mock = MockNative::delayed(Duration::from_millis(250));
    let [a, b] = pair(&mock).await;
    let record = login(&a, &mock).await;
    exchange(&a, &b).await;
    b.takeover(&record.id, 2).await;
    exchange(&b, &a).await;
    let access = b.accounts.access.clone();
    let id = record.id.clone();
    let before = mock.stats().refresh_calls;
    let refresh = tokio::spawn(async move { access.force_refresh(&id).await });
    tokio::time::timeout(Duration::from_secs(2), async {
        while mock.stats().refresh_calls == before {
            tokio::task::yield_now().await;
        }
    })
    .await
    .unwrap();
    a.accounts
        .update(
            &record.id,
            noli_gateway::auth::lifecycle::AccountUpdate {
                sync: Some(SecretSyncScope::ThisMachine),
                ..Default::default()
            },
        )
        .await
        .unwrap();
    receive_only(&b, &a).await;
    assert!(!b.sync.may_refresh(&record.id));
    assert!(refresh.await.unwrap().is_err());
    b.sync.tick().await.unwrap();
    assert_removed(&b, &record).await;
    assert!(a.accounts.access.access(&record.id).await.is_ok());
}

#[tokio::test]
async fn restart_resumes_explicit_fleet_scope_after_interrupted_publication() {
    let mock = MockNative::start().await;
    let [a, b] = pair(&mock).await;
    let record = login(&a, &mock).await;
    exchange(&a, &b).await;
    a.accounts
        .update(
            &record.id,
            noli_gateway::auth::lifecycle::AccountUpdate {
                sync: Some(SecretSyncScope::ThisMachine),
                ..Default::default()
            },
        )
        .await
        .unwrap();
    exchange(&a, &b).await;
    assert_removed(&b, &record).await;
    // Reproduce the persisted Fleet row before the new-epoch publish callback.
    let mut saved = a.accounts.accounts.get(&record.id).unwrap();
    saved.sync = SecretSyncScope::Fleet;
    a.accounts.accounts.upsert(saved).unwrap();
    let a = restart(a, &mock);
    a.sync.tick().await.unwrap();
    exchange(&a, &b).await;
    assert!(b.accounts.access.access(&record.id).await.is_ok());
}

#[tokio::test]
async fn remove_everywhere_withdraws_peer_and_fences_replay_after_restart() {
    async fn identified_login(node: &Node, mock: &MockNative) -> AccountRecord {
        let tokens = client(mock).login(ProviderFamily::OpenAi, &AccountId::generate(), Default::default(), Arc::new(|_| {}), &CancellationToken::new()).await.unwrap();
        let account = node.accounts.save(ProviderFamily::OpenAi, Channel::Subscription,
            "Personal".into(), SecretSyncScope::Fleet, SecretMaterial::OAuth(tokens), None).await.unwrap();
        node.sync.tick().await.unwrap();
        account
    }
    let mock = MockNative::start().await;
    let [a, b] = pair(&mock).await;
    let record = identified_login(&a, &mock).await;
    exchange(&a, &b).await;
    assert!(
        b.accounts
            .vault
            .get(&record.secret)
            .await
            .unwrap()
            .is_some()
    );
    let old = a.head(&record.id).await;
    a.accounts.remove(&record.id, true).await.unwrap();
    exchange(&a, &b).await;
    assert_removed(&a, &record).await;
    assert_removed(&b, &record).await;
    replay_envelope(&a, old.clone()).await;
    exchange(&a, &b).await;
    assert_removed(&b, &record).await;
    let a = restart(a, &mock);
    let b = restart(b, &mock);
    a.sync.tick().await.unwrap();
    b.sync.tick().await.unwrap();
    replay_envelope(&a, old).await;
    exchange(&a, &b).await;
    assert_removed(&a, &record).await;
    assert_removed(&b, &record).await;

    // Re-sign-in gets a fresh credential generation, but the peer's metrics
    // recognize the authenticated provider/email, not the user-editable label.
    let current = identified_login(&a, &mock).await;
    assert_ne!(current.id, record.id);
    exchange(&a, &b).await;
    assert_removed(&b, &record).await;
    assert!(b.ready(&current.id));
    let old_id = record.id.to_string();
    let current_id = current.id.to_string();
    b.replica.store.write_blocking(move |db| {
        let totals = serde_json::to_string(&noli_gateway::ledger::aggregate::Totals {
            requests: 1, attempts: 1, ..Default::default()
        }).unwrap();
        for id in [old_id, current_id] {
            let dimensions = serde_json::to_string(&("b", id, "open_ai", "model")).unwrap();
            db.execute("INSERT INTO usage_hourly(hour_ms,dimensions,totals) VALUES(0,?1,?2)", rusqlite::params![dimensions, totals]).unwrap();
        }
        Ok(())
    }).unwrap();
    let usage = noli_gateway::ledger::aggregate::UsageReader::new(b.replica.store.clone(), MachineId::new("b"));
    let rows = usage.breakdown(noli_gateway::ledger::aggregate::Query {
        from_ms: 0, to_ms: 3_600_000, machines: noli_gateway::ledger::aggregate::Machines::Fleet,
        accounts: Some(vec![record.id.to_string()]), models: None, thread_id: None, component: None,
    }, noli_gateway::ledger::aggregate::Dimension::Account, 10).unwrap();
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].key, current.id.to_string());
    assert_eq!(rows[0].label, current.label);
    assert_eq!(rows[0].totals.requests, 2);
}

#[tokio::test]
async fn scope_withdrawal_fences_peer_replay_and_restart_but_origin_refreshes() {
    let mock = MockNative::start().await;
    let [a, b] = pair(&mock).await;
    let record = login(&a, &mock).await;
    exchange(&a, &b).await;
    let old = a.head(&record.id).await;
    // The withdrawing machine must regain exclusive refresh even after failover.
    b.takeover(&record.id, old.version.epoch + 1).await;
    exchange(&b, &a).await;
    assert!(b.sync.may_refresh(&record.id));
    a.accounts
        .update(
            &record.id,
            noli_gateway::auth::lifecycle::AccountUpdate {
                sync: Some(SecretSyncScope::ThisMachine),
                ..Default::default()
            },
        )
        .await
        .unwrap();
    exchange(&a, &b).await;
    assert_removed(&b, &record).await;
    assert!(a.sync.may_refresh(&record.id));
    assert!(a.accounts.access.force_refresh(&record.id).await.is_ok());
    replay_envelope(&a, old.clone()).await;
    exchange(&a, &b).await;
    assert_removed(&b, &record).await;
    let a = restart(a, &mock);
    let b = restart(b, &mock);
    a.sync.tick().await.unwrap();
    b.sync.tick().await.unwrap();
    replay_envelope(&a, old).await;
    exchange(&a, &b).await;
    assert_removed(&b, &record).await;
    assert!(a.accounts.access.force_refresh(&record.id).await.is_ok());
    assert_eq!(
        a.accounts.accounts.get(&record.id).unwrap().sync,
        SecretSyncScope::ThisMachine
    );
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
    assert!(b.accounts.access.access(&record.id).await.is_ok());
    assert!(!b.sync.may_refresh(&record.id));
}

#[tokio::test]
async fn local_removal_preserves_peer_credential_and_refresh_ownership() {
    let mock = MockNative::start().await;
    let [a, b] = pair(&mock).await;
    let record = login(&a, &mock).await;
    exchange(&a, &b).await;
    b.accounts.remove(&record.id, false).await.unwrap();
    exchange(&a, &b).await;
    assert!(!b.accounts.settings.rule(&record.id).unwrap().enabled);
    assert!(a.accounts.access.access(&record.id).await.is_ok());
    assert!(
        b.accounts
            .vault
            .get(&record.secret)
            .await
            .unwrap()
            .is_some()
    );
    assert!(a.sync.may_refresh(&record.id));
}

#[tokio::test]
async fn withdrawal_received_before_crash_finishes_vault_cleanup_on_restart() {
    for retain_local in [false, true] {
        let mock = MockNative::start().await;
        let [a, b] = pair(&mock).await;
        let record = login(&a, &mock).await;
        exchange(&a, &b).await;
        if retain_local {
            a.accounts
                .update(
                    &record.id,
                    noli_gateway::auth::lifecycle::AccountUpdate {
                        sync: Some(SecretSyncScope::ThisMachine),
                        ..Default::default()
                    },
                )
                .await
                .unwrap();
        } else {
            a.accounts.remove(&record.id, true).await.unwrap();
        }
        // Persist signed receipt and fence refresh, but do not run vault projection.
        receive_only(&b, &a).await;
        assert!(!b.sync.may_refresh(&record.id));
        assert!(
            b.accounts
                .vault
                .get(&record.secret)
                .await
                .unwrap()
                .is_some()
        );
        let b = restart(b, &mock);
        b.sync.tick().await.unwrap();
        assert_removed(&b, &record).await;
        exchange(&a, &b).await;
        assert_removed(&b, &record).await;
    }
}

#[tokio::test]
async fn gateway_credentials_three_nodes_sign_in_once_revocation_and_canary() {
    let mock = MockNative::start().await;
    let [a, b, c] = fleet(&mock).await;
    let record = login(&a, &mock).await;
    exchange(&a, &b).await;
    exchange(&a, &c).await;
    for node in [&a, &b, &c] {
        assert!(node.accounts.access.access(&record.id).await.is_ok());
    }
    assert_eq!(mock.stats().login_calls, 1);
    assert_eq!(mock.stats().refreshes, 0);
    assert!(a.sync.may_refresh(&record.id));
    assert!(!b.sync.may_refresh(&record.id));
    let previous = a.head(&record.id).await;
    a.replica
        .set_grants(
            "c".into(),
            vec![noli_ui_api::gateway::GatewayDomain::Secrets],
            false,
        )
        .await
        .unwrap();
    a.sync.tick().await.unwrap();
    assert_eq!(mock.stats().refreshes, 1);
    let newest = a.head(&record.id).await;
    assert!(newest.version.sequence > previous.version.sequence);
    assert!(!newest.recipients.iter().any(|r| r.instance_id == "c"));
    exchange(&a, &b).await;
    assert_eq!(b.head(&record.id).await, newest);
    assert_eq!(c.head(&record.id).await, previous);
    let local = a
        .accounts
        .save(
            ProviderFamily::OpenAi,
            Channel::ApiKey { workspace_id: None },
            "Local".into(),
            SecretSyncScope::ThisMachine,
            SecretMaterial::ApiKey("local-only-canary".to_owned().into()),
            None,
        )
        .await
        .unwrap();
    a.sync.tick().await.unwrap();
    exchange(&a, &b).await;
    assert!(b.accounts.accounts.get(&local.id).is_none());
    for node in [&a, &b, &c] {
        let positive = std::fs::read(node.dir.path().join("secrets.json")).unwrap();
        assert!(positive.windows(b"synthetic-refresh".len()).any(|w| w == b"synthetic-refresh"));
        for file in std::fs::read_dir(node.dir.path().join("gateway")).unwrap() {
            let bytes = std::fs::read(file.unwrap().path()).unwrap();
            for canary in [
                b"synthetic-refresh".as_slice(),
                b"synthetic-access".as_slice(),
                b"local-only-canary".as_slice(),
            ] {
                assert!(
                    !bytes.windows(canary.len()).any(|w| w == canary),
                    "credential leaked to database/WAL"
                );
            }
        }
    }
}

#[tokio::test]
async fn gateway_credentials_partition_double_refresh_converges_to_needs_sign_in() {
    let mock = MockNative::start().await;
    let [a, b, c] = fleet(&mock).await;
    let record = login(&a, &mock).await;
    exchange(&a, &b).await;
    exchange(&a, &c).await;
    // Partition permits B to take epoch 2 while A has not observed it.
    b.takeover(&record.id, 2).await;
    a.accounts.access.force_refresh(&record.id).await.unwrap();
    assert!(b.accounts.access.force_refresh(&record.id).await.is_err());
    assert_eq!(mock.stats().reuse_detections, 1);
    exchange(&a, &b).await;
    exchange(&b, &c).await;
    exchange(&a, &c).await;
    for node in [&a, &b, &c] {
        assert!(!node.ready(&record.id));
        assert!(matches!(
            node.accounts.accounts.get(&record.id).unwrap().state,
            AccountState::NeedsSignIn { .. }
        ));
    }
    assert!(!a.sync.may_refresh(&record.id));
    assert!(b.sync.may_refresh(&record.id));
}

#[tokio::test]
async fn gateway_credentials_higher_epoch_refresh_and_nonrotating_revocation() {
    let mock = MockNative::start().await;
    let [a, b, c] = fleet(&mock).await;
    let record = login(&a, &mock).await;
    exchange(&a, &b).await;
    exchange(&a, &c).await;
    b.takeover(&record.id, 2).await;
    b.accounts.access.force_refresh(&record.id).await.unwrap();
    exchange(&a, &b).await;
    exchange(&b, &c).await;
    for node in [&a, &b, &c] {
        let head = node.head(&record.id).await;
        assert_eq!(head.version.epoch, 2);
        assert_eq!(head.author, "b");
        assert!(node.ready(&record.id));
    }
    assert_eq!(mock.stats().refreshes, 1);
    let key = a
        .accounts
        .save(
            ProviderFamily::OpenAi,
            Channel::ApiKey { workspace_id: None },
            "Key".into(),
            SecretSyncScope::Fleet,
            SecretMaterial::ApiKey("synthetic-key-canary".to_owned().into()),
            None,
        )
        .await
        .unwrap();
    a.sync.tick().await.unwrap();
    exchange(&a, &b).await;
    a.replica
        .set_grants(
            "c".into(),
            vec![noli_ui_api::gateway::GatewayDomain::Secrets],
            false,
        )
        .await
        .unwrap();
    a.sync.tick().await.unwrap();
    assert!(
        matches!(a.accounts.accounts.get(&key.id).unwrap().state, AccountState::Error { code } if code == "credential_replacement_required")
    );
    exchange(&a, &b).await;
    assert_eq!(
        mock.stats().refreshes,
        2,
        "remote lease holder rotates on signed revocation"
    );
    assert!(
        !b.head(&record.id)
            .await
            .recipients
            .iter()
            .any(|r| r.instance_id == "c")
    );
    assert!(matches!(
        b.accounts.accounts.get(&key.id).unwrap().state,
        AccountState::Error { .. }
    ));
    a.accounts
        .save(
            ProviderFamily::OpenAi,
            Channel::Subscription,
            "Reconnect".into(),
            SecretSyncScope::Fleet,
            b.accounts.vault.get(&record.secret).await.unwrap().unwrap(),
            Some(record.id.clone()),
        )
        .await
        .unwrap();
    exchange(&a, &b).await;
    assert_eq!(b.head(&record.id).await.version.epoch, 3);
    assert_eq!(b.head(&record.id).await.author, "a");
}

#[tokio::test]
async fn installed_credentials_distinguish_offline_membership_from_revocation() {
    use std::sync::atomic::Ordering;
    let mock = MockNative::start().await;
    let [a, b] = pair(&mock).await;
    let record = login(&a, &mock).await;
    exchange(&a, &b).await;
    b.sync.tick().await.unwrap();
    b.sync.reachability("a", false).await;
    assert!(b.accounts.access.access(&record.id).await.is_ok(), "offline is not revoked");
    b.replica.db_jobs.store(0, Ordering::Relaxed);
    b.vault_reads.store(0, Ordering::Relaxed);
    for _ in 0..100 {
        assert!(b.sync.may_access(&record.id));
        assert!(!b.sync.may_refresh(&record.id));
    }
    assert_eq!(b.replica.db_jobs.load(Ordering::Relaxed), 0);
    assert_eq!(b.vault_reads.load(Ordering::Relaxed), 0, "admission is an in-memory lookup");
    b.replica.settings.revoke("a").await.unwrap();
    b.sync.observe_leases().await.unwrap();
    assert!(!b.sync.may_access(&record.id), "receipt fences before asynchronous cleanup");
    assert!(b.accounts.access.access(&record.id).await.is_err());
    b.sync.tick().await.unwrap();
    assert_reconnect_required(&b, &record).await;
    let b = restart(b, &mock);
    b.sync.tick().await.unwrap();
    assert_reconnect_required(&b, &record).await;
    assert!(a.accounts.access.access(&record.id).await.is_ok(), "the creating machine retains its own account");
}

#[tokio::test]
async fn surviving_generation_recipients_keep_access_and_can_take_over_refresh() {
    for pending_head in [false, true] {
        let mock = MockNative::start().await;
        let [a, b, c] = fleet(&mock).await;
        let record = login(&a, &mock).await;
        exchange(&a, &b).await;
        exchange(&a, &c).await;
        if pending_head {
            let old = b.head(&record.id).await.version;
            let mut renamed = record.clone();
            renamed.label = "Renamed before revocation".into();
            a.accounts.accounts.upsert(renamed).unwrap();
            a.sync.tick().await.unwrap();
            receive_only(&b, &a).await;
            receive_only(&c, &a).await;
            assert!(b.head(&record.id).await.version.sequence > old.sequence);
            assert_eq!(b.accounts.accounts.get(&record.id).unwrap().label, record.label, "new head is not installed yet");
        }
        for node in [&b, &c] {
            node.replica.settings.revoke("a").await.unwrap();
            node.sync.tick().await.unwrap();
            assert!(node.accounts.access.access(&record.id).await.is_ok(), "another authorized generation recipient remains");
        }
        let epoch = b.head(&record.id).await.version.epoch;
        b.takeover(&record.id, epoch + 1).await;
        let before_refresh = mock.stats().refreshes;
        b.accounts.access.force_refresh(&record.id).await.unwrap();
        assert_eq!(mock.stats().refreshes, before_refresh + 1, "one explicit renewal on the new holder");
        exchange(&b, &c).await;
        assert_eq!(c.head(&record.id).await.author, "b");
        assert!(c.accounts.access.access(&record.id).await.is_ok());
        assert!(!c.sync.may_refresh(&record.id));
        assert_eq!(mock.stats().reuse_detections, 0, "later revocation receipts never reuse an old refresh credential");
    }
}

#[tokio::test]
async fn signed_recipient_revocation_overrides_a_surviving_pair() {
    let mock = MockNative::start().await;
    let [a, b, c] = fleet(&mock).await;
    let record = login(&a, &mock).await;
    exchange(&a, &b).await;
    exchange(&a, &c).await;
    a.replica.settings.revoke("b").await.unwrap();
    a.sync.observe_leases().await.unwrap();
    exchange(&a, &c).await;
    exchange(&c, &b).await;
    b.sync.tick().await.unwrap();
    assert_reconnect_required(&b, &record).await;
    assert!(c.accounts.access.access(&record.id).await.is_ok());
}

#[tokio::test]
async fn older_maintenance_snapshot_cannot_restore_revoked_admission() {
    let mock = MockNative::start().await;
    let [a, b] = pair(&mock).await;
    let record = login(&a, &mock).await;
    exchange(&a, &b).await;
    let account_guard = b.accounts.access.lock_account(&record.id).await;
    let (snapshotted, resume) = b.sync.pause_after_key_publication_for_test();
    let maintenance = tokio::spawn({ let sync = b.sync.clone(); async move { sync.tick().await } });
    tokio::time::timeout(Duration::from_secs(5), snapshotted).await.unwrap().unwrap();
    b.replica.settings.revoke("a").await.unwrap();
    b.sync.observe_leases().await.unwrap();
    assert!(!b.sync.may_access(&record.id));
    let published = b.sync.admission_publication_for_test();
    resume.send(()).unwrap();
    tokio::time::timeout(Duration::from_secs(5), published).await.unwrap().unwrap();
    assert!(b.accounts.accounts.get(&record.id).is_some(), "cleanup is still held by the account lock");
    assert!(!b.sync.may_access(&record.id), "the old writer snapshot cannot undo the newer denial");
    drop(account_guard);
    tokio::time::timeout(Duration::from_secs(5), maintenance).await.unwrap().unwrap().unwrap();
    assert_reconnect_required(&b, &record).await;
}

#[tokio::test]
async fn queued_publication_and_takeover_cannot_reauthorize_a_revoked_generation() {
    use std::sync::atomic::Ordering;
    for publish in [true, false] {
        let mock = MockNative::start().await;
        let [a, b] = pair(&mock).await;
        let record = login(&a, &mock).await;
        exchange(&a, &b).await;
        let d = Node::new("d", &mock);
        b.authorize(&d).await;
        d.authorize(&b).await;
        d.sync.tick().await.unwrap();
        receive_only(&b, &d).await;
        let before = b.head(&record.id).await;
        assert!(!before.recipients.iter().any(|recipient| recipient.instance_id == "d"));
        if publish { b.takeover(&record.id, before.version.epoch + 1).await; }
        else { b.sync.lapsed_remote_lease_for_test(record.id.as_str(), "a", now_ms() - 1); }
        let material = b.accounts.vault.get(&record.secret).await.unwrap().unwrap();
        let (entered, ready) = tokio::sync::oneshot::channel();
        let (release, held) = std::sync::mpsc::channel();
        let writer = tokio::spawn({ let store = b.replica.store.clone(); async move {
            store.write(move |_| {
                entered.send(()).unwrap();
                held.recv_timeout(Duration::from_secs(10)).unwrap();
                Ok(())
            }).await
        }});
        tokio::time::timeout(Duration::from_secs(5), ready).await.unwrap().unwrap();
        let jobs = b.replica.db_jobs.load(Ordering::Relaxed);
        let queued = tokio::spawn({ let sync = b.sync.clone(); let record = record.clone(); async move {
            if publish { sync.publish_for_test(record, material).await }
            else { sync.takeover_for_test(&record.id, now_ms() - 1).await }
        }});
        tokio::time::timeout(Duration::from_secs(5), async {
            while b.replica.db_jobs.load(Ordering::Relaxed) == jobs { tokio::task::yield_now().await; }
        }).await.unwrap();
        b.replica.settings.revoke("a").await.unwrap();
        release.send(()).unwrap();
        writer.await.unwrap().unwrap();
        assert!(tokio::time::timeout(Duration::from_secs(5), queued).await.unwrap().unwrap().is_err());
        let after = b.head(&record.id).await;
        assert_eq!(after.version, before.version);
        assert_eq!(after.author, before.author);
        assert!(!after.recipients.iter().any(|recipient| recipient.instance_id == "d"), "a new pair cannot launder the old credential");
        if !publish {
            let account = record.id.to_string();
            let holder = b.replica.transaction(move |db, membership, _| {
                Ok(sync::leases(db, &membership.group)?.into_iter().find(|lease| lease.account_id == account).unwrap().holder)
            }).await.unwrap();
            assert_eq!(holder, "a", "denied takeover never publishes an ownership change");
        }
    }
}

#[tokio::test]
async fn revoked_interrupted_install_without_an_account_row_removes_plaintext() {
    let mock = MockNative::start().await;
    let [a, b] = pair(&mock).await;
    let record = login(&a, &mock).await;
    receive_only(&b, &a).await;
    assert!(b.accounts.accounts.get(&record.id).is_none());
    let material = a.accounts.vault.get(&record.secret).await.unwrap().unwrap();
    b.accounts.vault.put(&record.secret, &material).await.unwrap();
    let b = restart(b, &mock);
    b.replica.settings.revoke("a").await.unwrap();
    b.sync.tick().await.unwrap();
    assert_removed(&b, &record).await;
    let b = restart(b, &mock);
    b.sync.tick().await.unwrap();
    assert_removed(&b, &record).await;
}

#[tokio::test]
async fn gateway_credentials_takeover_requires_monotonic_partition_and_token_expiry() {
    let mock = MockNative::start().await;
    let [a, b, c] = fleet(&mock).await;
    let record = login(&a, &mock).await;
    exchange(&a, &b).await;
    exchange(&a, &c).await;
    let Some(SecretMaterial::OAuth(mut tokens)) =
        b.accounts.vault.get(&record.secret).await.unwrap()
    else {
        panic!("OAuth fixture");
    };
    tokens.expires_ms = now_ms() - 1;
    b.accounts
        .vault
        .put(&record.secret, &SecretMaterial::OAuth(tokens))
        .await
        .unwrap();
    b.sync.reachability("a", false).await;
    b.sync.tick().await.unwrap();
    assert!(!b.sync.may_refresh(&record.id));
    tokio::time::pause();
    tokio::time::advance(Duration::from_millis(TTL_MS as u64 + 1)).await;
    // Keep wall-clock I/O and timer deadlines running normally after the jump.
    tokio::time::resume();
    b.sync.tick().await.unwrap();
    assert!(b.sync.may_refresh(&record.id));
    b.accounts.access.force_refresh(&record.id).await.unwrap();
    exchange(&b, &a).await;
    exchange(&b, &c).await;
    assert!(!a.sync.may_refresh(&record.id));
    assert!(!c.sync.may_refresh(&record.id));
    for node in [&a, &b, &c] {
        assert_eq!(node.head(&record.id).await.version.epoch, 2);
    }
    assert_eq!(mock.stats().refreshes, 1);
}

#[tokio::test]
async fn gateway_credentials_restart_replays_ciphertext_before_acknowledgement() {
    let mock = MockNative::start().await;
    let [a, b, _c] = fleet(&mock).await;
    let record = login(&a, &mock).await;
    // Receive the signed journal without running the external-vault consumer.
    for turn in 0..3 {
        let outgoing = if turn == 0 {
            b.replica.handshake("a".into()).await.unwrap()
        } else {
            b.replica.outgoing("a".into()).await.unwrap()
        };
        let response = a
            .replica
            .exchange(
                "b".into(),
                GatewaySyncPayload(serde_json::to_value(outgoing).unwrap()),
            )
            .await
            .unwrap();
        b.replica
            .receive("a".into(), serde_json::from_value(response.0).unwrap())
            .await
            .unwrap();
    }
    assert!(b.accounts.accounts.get(&record.id).is_none());
    let dir = b.dir;
    drop(b.sync);
    drop(b.accounts);
    drop(b.replica);
    let store = Arc::new(GatewayStore::open(dir.path()).unwrap());
    let replica = Arc::new(ReplicaService::new(
        store.clone(),
        Arc::new(NativeSettingsStore::open(dir.path(), "b".into()).unwrap()),
        CancellationToken::new(),
        Weak::new(),
    ));
    let vault = Arc::new(SecretStoreVault::new(Arc::new(
        crate::secrets::FileStore::new(dir.path().join("secrets.json")),
    )));
    let access = Arc::new(RefreshAccessProvider::new(
        store.clone(),
        vault.clone(),
        client(&mock),
        Arc::new(noli_gateway::auth::refresh::AlwaysRefreshGate),
    ));
    let replica_slot = Arc::new(std::sync::OnceLock::new());
    replica_slot.set(replica.clone()).unwrap();
    let accounts = Arc::new(AccountManager {
        accounts: store.clone(),
        vault: vault.clone(),
        settings: Arc::new(StoredAccountSettings {
            store,
            replica: replica_slot,
            machine: MachineId::new("b"),
        }),
        access,
        origin: MachineId::new("b"),
    });
    accounts.access.set_settings(accounts.settings.clone());
    let sync = Arc::new(SecretSync::new(
        Arc::downgrade(&replica),
        accounts.clone(),
        vault,
    ));
    accounts.access.set_gate(sync.clone());
    replica.secrets.set(sync.clone()).unwrap();
    let b = Node {
        dir,
        replica,
        sync,
        accounts,
        vault_reads: Arc::default(),
        vault_delete_failure: Arc::default(),
    };
    b.sync.tick().await.unwrap();
    assert!(b.accounts.access.access(&record.id).await.is_ok());
    b.sync.tick().await.unwrap();
    assert_eq!(mock.stats().refreshes, 0);
    assert_eq!(b.head(&record.id).await, a.head(&record.id).await);
}

#[tokio::test]
async fn gateway_credentials_paired_startup_waits_for_lease_but_local_accounts_do_not() {
    let mock = MockNative::start().await;
    let a = Node::new("a", &mock);
    let b = Node::new("b", &mock);
    let fleet = a
        .accounts
        .save(
            ProviderFamily::OpenAi,
            Channel::ApiKey { workspace_id: None },
            "Fleet".into(),
            SecretSyncScope::Fleet,
            SecretMaterial::ApiKey("startup-fleet-canary".to_owned().into()),
            None,
        )
        .await
        .unwrap();
    let local = a
        .accounts
        .save(
            ProviderFamily::OpenAi,
            Channel::ApiKey { workspace_id: None },
            "Local".into(),
            SecretSyncScope::ThisMachine,
            SecretMaterial::ApiKey("startup-local-canary".to_owned().into()),
            None,
        )
        .await
        .unwrap();
    assert!(a.sync.may_refresh(&fleet.id));
    a.authorize(&b).await;
    assert!(!a.sync.may_refresh(&fleet.id));
    assert!(a.sync.may_refresh(&local.id));
    a.sync.tick().await.unwrap();
    assert!(a.sync.may_refresh(&fleet.id));
    assert!(a.sync.may_refresh(&local.id));
}

#[tokio::test]
async fn custom_accounts_sync_keyed_and_keyless_loopback_material() {
    let mock = MockNative::start().await;
    let [a, b, _c] = fleet(&mock).await;
    for material in [
        SecretMaterial::NoKey,
        SecretMaterial::ApiKey("custom-sync-fixture".to_owned().into()),
    ] {
        let keyless = matches!(material, SecretMaterial::NoKey);
        let record = a
            .accounts
            .save(
                ProviderFamily::OpenAiCompatible,
                Channel::Custom {
                    base_url: "http://127.0.0.1:8080/v1".parse().unwrap(),
                },
                "Loopback custom".into(),
                SecretSyncScope::Fleet,
                material,
                None,
            )
            .await
            .unwrap();
        exchange(&a, &b).await;
        let remote = b.accounts.accounts.get(&record.id).unwrap();
        assert_eq!(remote.channel, record.channel);
        assert_eq!(remote.sync, SecretSyncScope::Fleet);
        let saved = b.accounts.vault.get(&remote.secret).await.unwrap().unwrap();
        assert_eq!(matches!(saved, SecretMaterial::NoKey), keyless);
        let grant = b.accounts.access.access(&record.id).await.unwrap();
        assert_eq!(
            matches!(grant.header, noli_gateway::auth::AuthHeader::None),
            keyless
        );
    }
    for url in [
        "http://127.0.0.1:8080/v1",
        "http://192.168.1.2/v1",
        "http://server.local/v1",
        "http://server/v1",
    ] {
        let local = a
            .accounts
            .save(
                ProviderFamily::OpenAiCompatible,
                Channel::Custom {
                    base_url: url.parse().unwrap(),
                },
                "Local custom".into(),
                SecretSyncScope::ThisMachine,
                SecretMaterial::NoKey,
                None,
            )
            .await
            .unwrap();
        exchange(&a, &b).await;
        assert!(b.accounts.accounts.get(&local.id).is_none());
        a.accounts.update(&local.id, noli_gateway::auth::lifecycle::AccountUpdate {
            sync: Some(SecretSyncScope::Fleet),
            ..Default::default()
        }).await.unwrap();
        exchange(&a, &b).await;
        assert_eq!(b.accounts.accounts.get(&local.id).unwrap().sync, SecretSyncScope::Fleet);
    }
}

// #340: after a restart, `Gateway::start` discovers before credential sync's
// first pass admits fleet credentials. The refusal must not be saved as a
// provider failure, and admission must list the models without a ten-minute tick.
#[tokio::test]
async fn restarted_recipient_lists_fleet_models_once_credential_sync_admits_them() {
    use axum::http::{Method, StatusCode};
    use noli_gateway::catalog::{CatalogStore, discover::DiscoveryWorker};
    use noli_gateway::provider::openai_compat::OpenAiCompatibleAdapter;
    use support::mock_upstream::{MockUpstream, Reply};
    let mock = MockNative::start().await;
    let [a, b] = pair(&mock).await;
    let upstream = MockUpstream::start().await;
    upstream.repeat(Method::GET, "/v1/models", Reply::json(StatusCode::OK, &serde_json::json!({"data":[{"id":"fleet-model"}]})));
    let record = a
        .accounts
        .save(
            ProviderFamily::OpenAiCompatible,
            Channel::Custom { base_url: format!("{}/v1/", upstream.base_url()).parse().unwrap() },
            "Fleet endpoint".into(),
            SecretSyncScope::Fleet,
            SecretMaterial::ApiKey("fleet-discovery-fixture".to_owned().into()),
            None,
        )
        .await
        .unwrap();
    exchange(&a, &b).await;
    assert!(b.accounts.access.access(&record.id).await.is_ok(), "installed before the restart");
    let b = restart(b, &mock);
    assert!(b.accounts.access.access(&record.id).await.is_err(), "fleet credentials wait for sync admission");
    let catalog = Arc::new(CatalogStore::new(b.replica.store.clone()));
    catalog.register(Arc::new(OpenAiCompatibleAdapter::new().unwrap())).unwrap();
    let worker = Arc::new(DiscoveryWorker::new(catalog, b.accounts.access.clone()));
    let cancel = CancellationToken::new();
    let running = tokio::spawn({
        let (worker, cancel) = (worker.clone(), cancel.clone());
        async move { worker.run(cancel).await }
    });
    // The startup pass runs at once and is refused.
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert!(upstream.requests().is_empty());
    assert!(b.replica.store.catalog_snapshot(&record.id).unwrap().is_none(), "a refusal is not a provider failure");
    b.sync.tick().await.unwrap();
    tokio::time::timeout(Duration::from_secs(5), async {
        while !b.replica.store.catalog_snapshot(&record.id).unwrap().is_some_and(|snapshot| snapshot.ok) {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .expect("admission lists the models without waiting for the next tick");
    assert_eq!(b.replica.store.catalog_snapshot(&record.id).unwrap().unwrap().models[0].id, "fleet-model");
    assert_eq!(upstream.requests().len(), 1);
    cancel.cancel();
    running.await.unwrap();
}

// Model a peer publishing signed ciphertext directly, without local add validation.
async fn publish_unchecked_account(node: &Node, record: AccountRecord, material: SecretMaterial) {
    node.replica
        .transaction(move |db, membership, signer| {
            let envelope = sync::seal::seal(
                &membership.group,
                &membership.local_author,
                sync::seal::Version {
                    epoch: 1,
                    sequence: 1,
                },
                sync::seal::SecretPayload::<()>::Inference { account: &record, material: &material },
                &sync::recipients(db, membership)?,
            )
            .unwrap();
            for value in [
                SecretOp::Lease(Lease::initial(
                    record.id.to_string(),
                    membership.local_author.clone(),
                    now_ms(),
                )),
                SecretOp::Envelope(envelope),
            ] {
                let op = journal::append(
                    db,
                    membership,
                    signer,
                    Domain::Secrets,
                    value.key(),
                    serde_json::to_value(value).unwrap(),
                    now_ms(),
                )?;
                journal::apply_with(db, membership, &op.id, sync::apply)?;
            }
            Ok(())
        })
        .await
        .unwrap();
}

#[tokio::test]
async fn receiver_rejects_invalid_credential_material() {
    use axum::http::{Method, StatusCode};
    use noli_gateway::{
        auth::SecretRef,
        caller::TokenScope,
        catalog::{CatalogStore, discover::DiscoveryWorker},
        provider::openai_compat::OpenAiCompatibleAdapter,
    };
    use support::mock_upstream::{MockUpstream, Reply};
    let mock = MockNative::start().await;
    let [a, b] = pair(&mock).await;
    let upstream = MockUpstream::start().await;
    let base_url = format!("{}/v1/", upstream.base_url());
    upstream.repeat(
        Method::GET,
        "/v1/models",
        Reply::json(
            StatusCode::OK,
            &serde_json::json!({"data":[{"id":"local-only-model"}]}),
        ),
    );
    let catalog = Arc::new(CatalogStore::new(b.replica.store.clone()));
    catalog
        .register(Arc::new(OpenAiCompatibleAdapter::new().unwrap()))
        .unwrap();
    let worker = DiscoveryWorker::new(catalog.clone(), b.accounts.access.clone());
    let scope = TokenScope {
        models: None,
        budget_usd_micros: None,
        expires_ms: i64::MAX,
    };
    let mut cases = Vec::new();
    cases.extend([
        (
            ProviderFamily::OpenAi,
            Channel::ApiKey { workspace_id: None },
            SecretMaterial::NoKey,
        ),
        (
            ProviderFamily::OpenAiCompatible,
            Channel::ApiKey { workspace_id: None },
            SecretMaterial::NoKey,
        ),
        (
            ProviderFamily::OpenAi,
            Channel::Custom {
                base_url: "https://inference.example/v1".parse().unwrap(),
            },
            SecretMaterial::NoKey,
        ),
        (
            ProviderFamily::OpenAiCompatible,
            Channel::Custom {
                base_url: "https://inference.example/v1".parse().unwrap(),
            },
            SecretMaterial::ApiKey(String::new().into()),
        ),
    ]);
    for (family, channel) in [
        (ProviderFamily::OpenCode, Channel::ApiKey { workspace_id: None }),
        (ProviderFamily::OpenCodeGo, Channel::Subscription),
        (ProviderFamily::Cursor, Channel::Subscription),
    ] {
        for material in [
            SecretMaterial::NoKey,
            SecretMaterial::ApiKey(String::new().into()),
        ] {
            cases.push((family, channel.clone(), material));
        }
    }
    for (family, channel, material) in cases {
        let id = AccountId::generate();
        let record = AccountRecord {
            secret: SecretRef::for_account(&id),
            id,
            family,
            channel,
            label: "Peer supplied".into(),
            plan: None,
            state: AccountState::Ready,
            origin: a.accounts.origin.clone(),
            sync: SecretSyncScope::Fleet,
            created_ms: now_ms(),
            updated_ms: now_ms(),
        };
        publish_unchecked_account(&a, record.clone(), material).await;
        exchange(&a, &b).await;
        b.sync.tick().await.unwrap();
        assert_eq!(b.head(&record.id).await.account_id, record.id.as_str());
        assert!(b.accounts.accounts.get(&record.id).is_none());
        assert!(
            b.accounts
                .vault
                .get(&record.secret)
                .await
                .unwrap()
                .is_none()
        );
        assert!(b.accounts.access.access(&record.id).await.is_err());
        let account = record.id.to_string();
        let (rows, installed): (i64, bool) = b.replica.transaction(move |db, membership, _| {
            Ok((db.query_row("SELECT count(*) FROM accounts WHERE id=?1", [&account], |row| row.get(0))?,
                db.query_row("SELECT installed FROM secret_sync_heads WHERE group_id=?1 AND account_id=?2", rusqlite::params![membership.group, account], |row| row.get(0))?))
        }).await.unwrap();
        assert_eq!((rows, installed), (0, false));
        worker
            .refresh_at(now_ms(), &CancellationToken::new())
            .await
            .unwrap();
        assert!(
            catalog
                .snapshot(now_ms())
                .unwrap()
                .projection(&scope, now_ms())
                .unwrap()
                .providers
                .is_empty()
        );
        assert!(upstream.requests().is_empty());
    }
    // Positive control: the same local endpoint is discoverable with receiver consent.
    b.accounts
        .save(
            ProviderFamily::OpenAiCompatible,
            Channel::Custom {
                base_url: base_url.parse().unwrap(),
            },
            "Local consent".into(),
            SecretSyncScope::ThisMachine,
            SecretMaterial::NoKey,
            None,
        )
        .await
        .unwrap();
    worker
        .refresh_at(now_ms(), &CancellationToken::new())
        .await
        .unwrap();
    assert_eq!(upstream.requests().len(), 1);
    assert!(
        !catalog
            .snapshot(now_ms())
            .unwrap()
            .projection(&scope, now_ms())
            .unwrap()
            .providers
            .is_empty()
    );
}

#[tokio::test]
async fn keyless_peer_revocation_reseals_without_disabling_remaining_accounts() {
    let mock = MockNative::start().await;
    let [a, b, c] = fleet(&mock).await;
    let record = a
        .accounts
        .save(
            ProviderFamily::OpenAiCompatible,
            Channel::Custom {
                base_url: "https://inference.example/v1".parse().unwrap(),
            },
            "Public keyless".into(),
            SecretSyncScope::Fleet,
            SecretMaterial::NoKey,
            None,
        )
        .await
        .unwrap();
    exchange(&a, &b).await;
    exchange(&a, &c).await;
    let previous = a.head(&record.id).await;
    assert!(previous.recipients.iter().any(|r| r.instance_id == "c"));
    a.replica
        .set_grants(
            "c".into(),
            vec![noli_ui_api::gateway::GatewayDomain::Secrets],
            false,
        )
        .await
        .unwrap();
    a.sync.tick().await.unwrap();
    exchange(&a, &b).await;
    let newest = a.head(&record.id).await;
    assert!(newest.version.sequence > previous.version.sequence);
    assert!(!newest.recipients.iter().any(|r| r.instance_id == "c"));
    assert_eq!(b.head(&record.id).await, newest);
    assert_eq!(c.head(&record.id).await, previous);
    for node in [&a, &b] {
        assert!(node.ready(&record.id));
        assert!(matches!(
            node.accounts
                .access
                .access(&record.id)
                .await
                .unwrap()
                .header,
            noli_gateway::auth::AuthHeader::None
        ));
        assert!(matches!(
            node.accounts
                .vault
                .get(&record.secret)
                .await
                .unwrap()
                .unwrap(),
            SecretMaterial::NoKey
        ));
    }
    assert_eq!(mock.stats().refreshes, 0);
}

#[tokio::test]
async fn api_key_fleet_scope_withdrawal_removes_peer_and_replay_cannot_reinstall() {
    let mock = MockNative::start().await;
    let [a, b] = pair(&mock).await;
    let record = a
        .accounts
        .save(
            ProviderFamily::OpenAi,
            Channel::ApiKey { workspace_id: None },
            "Scoped API key".into(),
            SecretSyncScope::Fleet,
            SecretMaterial::ApiKey("synthetic-scope-withdrawal-key".to_owned().into()),
            None,
        )
        .await
        .unwrap();
    exchange(&a, &b).await;
    assert!(b.accounts.access.access(&record.id).await.is_ok());
    let envelope = a.head(&record.id).await;
    a.accounts
        .update(
            &record.id,
            noli_gateway::auth::lifecycle::AccountUpdate {
                sync: Some(SecretSyncScope::ThisMachine),
                ..Default::default()
            },
        )
        .await
        .unwrap();
    exchange(&a, &b).await;
    assert_removed(&b, &record).await;
    assert_eq!(
        a.accounts.accounts.get(&record.id).unwrap().sync,
        SecretSyncScope::ThisMachine
    );
    assert!(a.accounts.access.access(&record.id).await.is_ok());
    replay_envelope(&a, envelope.clone()).await;
    exchange(&a, &b).await;
    assert_removed(&b, &record).await;
    let a = restart(a, &mock);
    let b = restart(b, &mock);
    a.sync.tick().await.unwrap();
    b.sync.tick().await.unwrap();
    replay_envelope(&a, envelope).await;
    exchange(&a, &b).await;
    assert_removed(&b, &record).await;
    let account = record.id.to_string();
    b.replica
        .transaction(move |db, membership, _| {
            assert!(sync::head(db, &membership.group, &account)?.is_none());
            assert!(
                sync::withdrawal(db, &membership.group, &account)?
                    .is_some_and(|withdrawal| withdrawal.retain_local && withdrawal.installed)
            );
            Ok(())
        })
        .await
        .unwrap();
    assert!(a.accounts.access.access(&record.id).await.is_ok());
    // Explicit sharing is a new authorized generation, not replay recovery.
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
    exchange(&a, &b).await;
    assert!(b.accounts.access.access(&record.id).await.is_ok());
}

#[tokio::test]
async fn pending_credential_rechecks_author_domain_grant_before_unsealing() {
    let mock = MockNative::start().await;
    let [a, b] = pair(&mock).await;
    let record = login(&a, &mock).await;
    receive_only(&b, &a).await;
    assert!(b.accounts.accounts.get(&record.id).is_none());
    assert!(b.accounts.vault.get(&record.secret).await.unwrap().is_none());
    b.replica
        .set_grants(
            "a".into(),
            vec![noli_ui_api::gateway::GatewayDomain::Secrets],
            false,
        )
        .await
        .unwrap();
    let b = restart(b, &mock);
    b.sync.tick().await.unwrap();
    assert_removed(&b, &record).await;
    assert!(b.sync.canonical(&record.id).await.unwrap().is_none());
    b.replica
        .set_grants(
            "a".into(),
            vec![noli_ui_api::gateway::GatewayDomain::Secrets],
            true,
        )
        .await
        .unwrap();
    b.sync.tick().await.unwrap();
    assert!(b.accounts.access.access(&record.id).await.is_ok());
}

#[tokio::test]
async fn fleet_revocation_veto_blocks_pending_and_replayed_foreign_author_envelopes() {
    let mock = MockNative::start().await;
    let [a, b, c] = fleet(&mock).await;
    let blocked = login(&a, &mock).await;
    let pending = a.head(&blocked.id).await;
    receive_only(&b, &a).await;
    assert!(b.accounts.accounts.get(&blocked.id).is_none());
    c.replica
        .set_grants(
            "a".into(),
            vec![noli_ui_api::gateway::GatewayDomain::Secrets],
            false,
        )
        .await
        .unwrap();
    receive_only(&b, &c).await;
    b.replica
        .transaction(|db, membership, _| {
            assert!(domains::has_grant(db, "a", Domain::Secrets)?);
            assert!(sync::revocations(db, membership, false)?
                .iter()
                .any(|(author, _)| author == "a"));
            Ok(())
        })
        .await
        .unwrap();
    // A new, non-revoked author's credential remains independently installable.
    let allowed = c
        .accounts
        .save(
            ProviderFamily::OpenAiCompatible,
            Channel::Custom {
                base_url: "https://inference.example/v1".parse().unwrap(),
            },
            "Independent keyless account".into(),
            SecretSyncScope::Fleet,
            SecretMaterial::NoKey,
            None,
        )
        .await
        .unwrap();
    receive_only(&b, &c).await;
    b.sync.tick().await.unwrap();
    assert_removed(&b, &blocked).await;
    assert!(b.sync.canonical(&blocked.id).await.unwrap().is_none());
    assert!(b.accounts.access.access(&allowed.id).await.is_ok());
    // Re-signing the old ciphertext under a fresh operation does not restore
    // the foreign author's continuing authorization, including after restart.
    replay_envelope(&a, pending.clone()).await;
    receive_only(&b, &a).await;
    b.sync.tick().await.unwrap();
    assert_removed(&b, &blocked).await;
    let b = restart(b, &mock);
    b.sync.tick().await.unwrap();
    assert_removed(&b, &blocked).await;
    assert!(b.sync.canonical(&blocked.id).await.unwrap().is_none());
    assert!(b.accounts.access.access(&allowed.id).await.is_ok());
    let envelope = b.head(&blocked.id).await;
    assert_eq!(envelope, pending);
    // The latest signed grant supersedes only its issuer's prior veto.
    c.replica
        .set_grants(
            "a".into(),
            vec![noli_ui_api::gateway::GatewayDomain::Secrets],
            true,
        )
        .await
        .unwrap();
    receive_only(&b, &c).await;
    b.sync.tick().await.unwrap();
    assert!(b.accounts.access.access(&blocked.id).await.is_ok());
}

#[tokio::test]
async fn authenticated_withdrawal_receipt_fences_access_before_vault_cleanup() {
    for material in [
        SecretMaterial::ApiKey("synthetic-receipt-key".to_owned().into()),
        SecretMaterial::NoKey,
        SecretMaterial::OAuth(noli_gateway::auth::OAuthTokenSet { scopes: Default::default(), access: "synthetic-receipt-access".to_owned().into(),
        refresh: Some("synthetic-receipt-refresh".to_owned().into()),
        expires_ms: i64::MAX,
        id_token: None,
        extra: Default::default(), }),
    ] {
        let mock = MockNative::start().await;
        let [a, b] = pair(&mock).await;
        let (family, channel) = match &material {
            SecretMaterial::NoKey => (
                ProviderFamily::OpenAiCompatible,
                Channel::Custom {
                    base_url: "https://inference.example/v1".parse().unwrap(),
                },
            ),
            SecretMaterial::OAuth(_) => (ProviderFamily::OpenAi, Channel::Subscription),
            _ => (ProviderFamily::OpenAi, Channel::ApiKey { workspace_id: None }),
        };
        let record = a
            .accounts
            .save(
                family,
                channel,
                "Receipt-time fence".into(),
                SecretSyncScope::Fleet,
                material,
                None,
            )
            .await
            .unwrap();
        exchange(&a, &b).await;
        // A non-holder has fully usable credentials until explicit withdrawal.
        assert!(!b.sync.may_refresh(&record.id));
        assert!(b.sync.may_access(&record.id));
        assert!(b.accounts.access.access(&record.id).await.is_ok());
        a.accounts
            .update(
                &record.id,
                noli_gateway::auth::lifecycle::AccountUpdate {
                    sync: Some(SecretSyncScope::ThisMachine),
                    ..Default::default()
                },
            )
            .await
            .unwrap();
        // Persist/observe the authenticated signed withdrawal, but deliberately
        // do not invoke apply_pending/tick's asynchronous external-vault effects.
        receive_only(&b, &a).await;
        assert!(b.accounts.accounts.get(&record.id).is_some());
        assert!(b.accounts.vault.get(&record.secret).await.unwrap().is_some());
        assert!(!b.sync.may_access(&record.id));
        assert!(matches!(
            b.accounts.access.access(&record.id).await,
            Err(noli_gateway::auth::AuthError::MissingCredential(id)) if id == record.id
        ));
        assert!(a.sync.may_access(&record.id));
        assert!(a.accounts.access.access(&record.id).await.is_ok());
        assert_eq!(
            a.accounts.accounts.get(&record.id).unwrap().sync,
            SecretSyncScope::ThisMachine
        );
        b.sync.tick().await.unwrap();
        assert_removed(&b, &record).await;
    }
}

#[tokio::test]
async fn restart_fences_durable_withdrawal_before_tick_and_failed_recovery_cannot_reopen() {
    for material in [
        SecretMaterial::ApiKey("synthetic-startup-key".to_owned().into()),
        SecretMaterial::OAuth(noli_gateway::auth::OAuthTokenSet { scopes: Default::default(), access: "synthetic-startup-access".to_owned().into(),
        refresh: Some("synthetic-startup-refresh".to_owned().into()),
        expires_ms: i64::MAX,
        id_token: None,
        extra: Default::default(), }),
    ] {
        let mock = MockNative::start().await;
        let [a, b] = pair(&mock).await;
        let channel = if matches!(material, SecretMaterial::OAuth(_)) {
            Channel::Subscription
        } else {
            Channel::ApiKey { workspace_id: None }
        };
        let mut shared = Vec::new();
        for label in ["Withdraw before crash", "Healthy fleet control"] {
            shared.push(a.accounts.save(
                ProviderFamily::OpenAi,
                channel.clone(),
                label.into(),
                SecretSyncScope::Fleet,
                material.clone(),
                None,
            ).await.unwrap());
        }
        let withdrawn = &shared[0];
        let healthy = &shared[1];
        let private = b.accounts.save(
            ProviderFamily::OpenAi,
            channel,
            "Never shared local control".into(),
            SecretSyncScope::ThisMachine,
            material,
            None,
        ).await.unwrap();
        exchange(&a, &b).await;
        for record in [withdrawn, healthy, &private] {
            assert!(b.accounts.access.access(&record.id).await.is_ok());
        }
        a.accounts.update(&withdrawn.id,
            noli_gateway::auth::lifecycle::AccountUpdate {
                sync: Some(SecretSyncScope::ThisMachine),
                ..Default::default()
            },
        ).await.unwrap();
        receive_only(&b, &a).await;
        assert!(b.accounts.accounts.get(&withdrawn.id).is_some());
        assert!(b.accounts.vault.get(&withdrawn.secret).await.unwrap().is_some());
        let b = restart(b, &mock);
        // The persisted Ready row/vault still exist before any recovery work.
        assert!(b.accounts.accounts.get(&withdrawn.id).is_some());
        assert!(b.accounts.vault.get(&withdrawn.secret).await.unwrap().is_some());
        for record in [withdrawn, healthy] {
            assert!(!b.sync.may_access(&record.id));
            assert!(matches!(b.accounts.access.access(&record.id).await,
                Err(noli_gateway::auth::AuthError::MissingCredential(id)) if id == record.id
            ));
        }
        assert!(b.accounts.access.access(&private.id).await.is_ok());
        let a = restart(a, &mock);
        // An owner retaining the now-private credential does not wait for Mesh.
        assert!(a.accounts.access.access(&withdrawn.id).await.is_ok());
        b.replica.cancel.cancel();
        assert!(b.sync.tick().await.is_err());
        for record in [withdrawn, healthy] {
            assert!(!b.sync.may_access(&record.id));
            assert!(b.accounts.access.access(&record.id).await.is_err());
        }
        assert!(b.accounts.access.access(&private.id).await.is_ok());
        let b = restart(b, &mock);
        assert!(b.accounts.access.access(&withdrawn.id).await.is_err());
        assert!(b.accounts.access.access(&healthy.id).await.is_err());
        b.sync.tick().await.unwrap();
        assert_removed(&b, withdrawn).await;
        assert!(b.sync.may_access(&healthy.id));
        assert!(b.accounts.access.access(&healthy.id).await.is_ok());
        assert!(b.accounts.access.access(&private.id).await.is_ok());
        assert!(a.accounts.access.access(&withdrawn.id).await.is_ok());
    }
}

#[tokio::test]
async fn fleet_veto_blocks_new_current_generation_withdrawal_and_lease_controls() {
    let mock = MockNative::start().await;
    let [a, b, c] = fleet(&mock).await;
    let record = a.accounts.save(
        ProviderFamily::OpenAiCompatible,
        Channel::Custom { base_url: "https://inference.example/v1".parse().unwrap() },
        "Current generation control".into(),
        SecretSyncScope::Fleet,
        SecretMaterial::NoKey,
        None,
    ).await.unwrap();
    exchange(&a, &b).await;
    exchange(&a, &c).await;
    let account = record.id.to_string();
    let (generation, original_lease) = a.replica.transaction(move |db, membership, _| {
        let generation = sync::head_id(db, &membership.group, &account)?.unwrap();
        let lease = sync::leases(db, &membership.group)?.into_iter()
            .find(|lease| lease.account_id == account).unwrap();
        assert!(sync::head(db, &membership.group, &account)?.unwrap()
            .recipients.iter().any(|recipient| recipient.instance_id == "b"));
        Ok((generation, lease))
    }).await.unwrap();
    c.replica.set_grants("b".into(),
        vec![noli_ui_api::gateway::GatewayDomain::Secrets], false,
    ).await.unwrap();
    receive_only(&a, &c).await;
    a.replica.transaction(|db, membership, _| {
        assert!(domains::has_grant(db, "b", Domain::Secrets)?);
        assert!(sync::revocations(db, membership, false)?.iter()
            .any(|(author, _)| author == "b"));
        Ok(())
    }).await.unwrap();
    let mut controls = Vec::new();
    for value in [
        SecretOp::Withdraw {
            account_id: record.id.to_string(),
            version: sync::seal::Version { epoch: original_lease.epoch + 10, sequence: 1 },
            generation: Some(generation.clone()),
            retain_local: false,
        },
        SecretOp::Lease(Lease {
            account_id: record.id.to_string(),
            holder: "b".into(),
            epoch: original_lease.epoch + 20,
            granted_ms: now_ms(),
            ttl_ms: TTL_MS,
        }),
    ] {
        controls.push(b.replica.append(Domain::Secrets, value.key(),
            serde_json::to_value(value).unwrap(),
        ).await.unwrap().id);
    }
    receive_only(&a, &b).await;
    assert!(a.sync.may_access(&record.id));
    assert!(a.sync.may_refresh(&record.id));
    assert!(a.accounts.access.access(&record.id).await.is_ok());
    let account = record.id.to_string();
    let before_tick = original_lease.clone();
    a.replica.transaction(move |db, membership, _| {
        assert!(sync::withdrawal(db, &membership.group, &account)?.is_none());
        assert_eq!(sync::head_id(db, &membership.group, &account)?, Some(generation));
        assert_eq!(sync::leases(db, &membership.group)?.into_iter()
            .find(|lease| lease.account_id == account), Some(before_tick));
        for id in controls {
            assert!(journal::operation(db, &id)?.is_some(), "signed hostile control was not received");
            let applied: bool = db.query_row(
                "SELECT EXISTS(SELECT 1 FROM replica_applied WHERE domain=?1 AND author=?2 AND seq=?3)",
                rusqlite::params![Domain::Secrets.as_str(), id.author, sync::sql_number(id.seq)?],
                |row| row.get(0),
            )?;
            assert!(!applied, "vetoed controls must not obtain admission receipts");
        }
        Ok(())
    }).await.unwrap();
    a.sync.tick().await.unwrap();
    assert!(a.sync.may_access(&record.id));
    assert!(a.sync.may_refresh(&record.id));
    assert!(a.accounts.access.access(&record.id).await.is_ok());
    let account = record.id.to_string();
    a.replica.transaction(move |db, membership, _| {
        assert!(sync::withdrawal(db, &membership.group, &account)?.is_none());
        assert_eq!(sync::leases(db, &membership.group)?.into_iter()
            .find(|lease| lease.account_id == account), Some(original_lease));
        Ok(())
    }).await.unwrap();
}

#[tokio::test]
async fn retained_owner_permanent_withdrawal_stays_fenced_before_restart_recovery() {
    for material in [
        SecretMaterial::ApiKey("synthetic-retained-owner-key".to_owned().into()),
        SecretMaterial::OAuth(noli_gateway::auth::OAuthTokenSet { scopes: Default::default(), access: "synthetic-retained-owner-access".to_owned().into(),
        refresh: Some("synthetic-retained-owner-refresh".to_owned().into()),
        expires_ms: i64::MAX,
        id_token: None,
        extra: Default::default(), }),
    ] {
        let mock = MockNative::start().await;
        let [a, b] = pair(&mock).await;
        let channel = if matches!(material, SecretMaterial::OAuth(_)) {
            Channel::Subscription
        } else {
            Channel::ApiKey { workspace_id: None }
        };
        let private = a.accounts.save(
            ProviderFamily::OpenAi,
            channel.clone(),
            "Never shared private control".into(),
            SecretSyncScope::ThisMachine,
            material.clone(),
            None,
        ).await.unwrap();
        let record = a.accounts.save(
            ProviderFamily::OpenAi,
            channel,
            "Formerly shared retained owner".into(),
            SecretSyncScope::Fleet,
            material,
            None,
        ).await.unwrap();
        exchange(&a, &b).await;
        a.accounts.update(&record.id, noli_gateway::auth::lifecycle::AccountUpdate {
            sync: Some(SecretSyncScope::ThisMachine),
            ..Default::default()
        }).await.unwrap();
        exchange(&a, &b).await;
        let a = restart(a, &mock);
        // A valid retained-local barrier must permit the owner's private copy.
        assert_eq!(a.accounts.accounts.get(&record.id).unwrap().sync, SecretSyncScope::ThisMachine);
        assert!(a.accounts.access.access(&record.id).await.is_ok());
        assert!(a.accounts.access.access(&private.id).await.is_ok());
        let account = record.id.to_string();
        a.replica.transaction(move |db, membership, signer| {
            let retained = sync::withdrawal(db, &membership.group, &account)?.unwrap();
            assert!(retained.retain_local);
            let generation = sync::withdrawn_generation(db, &retained)?;
            let value = SecretOp::Withdraw {
                account_id: account,
                version: sync::seal::Version { epoch: retained.version.epoch + 1, sequence: 1 },
                generation: Some(generation),
                retain_local: false,
            };
            let operation = journal::append(db, membership, signer, Domain::Secrets,
                value.key(), serde_json::to_value(value).unwrap(), now_ms(),
            )?;
            journal::apply_with(db, membership, &operation.id, sync::apply)?;
            Ok(())
        }).await.unwrap();
        // Crash after the permanent signed effect commits but before the
        // external vault and Ready ThisMachine row are deleted.
        assert!(a.accounts.accounts.get(&record.id).is_some());
        assert!(a.accounts.vault.get(&record.secret).await.unwrap().is_some());
        let a = restart(a, &mock);
        assert!(a.accounts.accounts.get(&record.id).is_some());
        assert!(a.accounts.vault.get(&record.secret).await.unwrap().is_some());
        assert!(!a.sync.may_access(&record.id));
        assert!(matches!(a.accounts.access.access(&record.id).await,
            Err(noli_gateway::auth::AuthError::MissingCredential(id)) if id == record.id
        ));
        assert!(a.accounts.access.access(&private.id).await.is_ok());
        a.replica.cancel.cancel();
        assert!(a.sync.tick().await.is_err());
        assert!(!a.sync.may_access(&record.id));
        assert!(a.accounts.access.access(&record.id).await.is_err());
        assert!(a.accounts.access.access(&private.id).await.is_ok());
        let a = restart(a, &mock);
        assert!(a.accounts.access.access(&record.id).await.is_err());
        a.sync.tick().await.unwrap();
        assert_removed(&a, &record).await;
        assert!(a.accounts.access.access(&private.id).await.is_ok());
    }
}

#[tokio::test]
async fn failed_startup_fence_preload_denies_all_credentials_until_recovery() {
    let mock = MockNative::start().await;
    let [a, b] = pair(&mock).await;
    let shared = login(&a, &mock).await;
    let private = b.accounts.save(
        ProviderFamily::OpenAi,
        Channel::ApiKey { workspace_id: None },
        "Private startup control".into(),
        SecretSyncScope::ThisMachine,
        SecretMaterial::ApiKey("synthetic-preload-control".to_owned().into()),
        None,
    ).await.unwrap();
    exchange(&a, &b).await;
    b.replica.cancel.cancel();
    let sync = Arc::new(SecretSync::new(
        Arc::downgrade(&b.replica), b.accounts.clone(),
        Arc::new(SecretStoreVault::new(Arc::new(crate::secrets::FileStore::new(
            b.dir.path().join("secrets.json"),
        )))),
    ));
    b.accounts.access.set_gate(sync.clone());
    for record in [&shared, &private] {
        assert!(!sync.may_access(&record.id));
        assert!(b.accounts.access.access(&record.id).await.is_err());
    }
    assert!(sync.tick().await.is_err());
    for record in [&shared, &private] {
        assert!(!sync.may_access(&record.id));
        assert!(b.accounts.access.access(&record.id).await.is_err());
    }
    drop(sync);
    let b = restart(b, &mock);
    // A successful durable preload restores genuinely never-shared access,
    // while normal Fleet startup admission still waits for the first tick.
    assert!(b.accounts.access.access(&private.id).await.is_ok());
    assert!(b.accounts.access.access(&shared.id).await.is_err());
    b.sync.tick().await.unwrap();
    assert!(b.accounts.access.access(&shared.id).await.is_ok());
}

mod native_forge {
    use super::*;
    use crate::{forge_accounts::{ForgeSecret, ForgeSecretSync}, runtime::{RuntimeConfig, ServerIdentity}, secrets::{FileStore, SecretStore}};
    use noli_forge::{ForgeError, transport::{ApiRequest, CaTrust, ForgeRequester, MutationMethod}};
    use noli_ui_api::*;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
    use tokio::net::{UnixListener, UnixStream};
    use sha2::{Digest, Sha256};
    use tokio_rustls::{TlsAcceptor, rustls};
    use zeroize::Zeroizing;

    const ALICE: &str = "fleet-native-alice-credential-167";
    const BOB: &str = "fleet-native-bob-credential-167";
    const PRIVATE: &str = "fleet-native-machine-only-167";
    const REFRESH: &str = "fleet-native-original-refresh-167";
    const ROTATED: &str = "fleet-native-rotated-access-167";
    const NEXT_REFRESH: &str = "fleet-native-rotated-refresh-167";

    struct Fixture {
        origin: ForgeOrigin,
        pem: String,
        seen: Arc<parking_lot::Mutex<Vec<(String, String)>>>,
        rotations: Arc<AtomicUsize>,
        held: Arc<tokio::sync::Notify>,
        refresh_mode: Arc<AtomicUsize>,
        refresh_entered: Arc<tokio::sync::Notify>,
        refresh_release: Arc<tokio::sync::Notify>,
        cancel: CancellationToken,
    }
    impl Drop for Fixture { fn drop(&mut self) { self.cancel.cancel(); } }
    impl Fixture {
        async fn start() -> Self {
            let _ = rustls::crypto::aws_lc_rs::default_provider().install_default();
            let certificate = rcgen::generate_simple_self_signed(vec!["127.0.0.1".into()]).unwrap();
            let pem = certificate.cert.pem();
            let key = rustls::pki_types::PrivatePkcs8KeyDer::from(certificate.signing_key.serialize_der());
            let config = rustls::ServerConfig::builder().with_no_client_auth().with_single_cert(vec![certificate.cert.der().clone()], key.into()).unwrap();
            let acceptor = TlsAcceptor::from(Arc::new(config));
            let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
            let base = format!("https://{}", listener.local_addr().unwrap());
            let origin = ForgeOrigin { artifact_registry_base: None, id: ForgeOriginId(base.clone()), provider: ForgeKind::Gitlab, web_base: base.clone(), rest_base: format!("{base}/api/v4"), graphql_base: None, ca_policy: Some(CaTrust::from_pem(pem.as_bytes()).unwrap().policy_ref()), revision: 1 };
            let seen = Arc::new(parking_lot::Mutex::new(Vec::new()));
            let rotations = Arc::new(AtomicUsize::new(0));
            let held = Arc::new(tokio::sync::Notify::new());
            let refresh_mode = Arc::new(AtomicUsize::new(0));
            let refresh_entered = Arc::new(tokio::sync::Notify::new());
            let refresh_release = Arc::new(tokio::sync::Notify::new());
            let cancel = CancellationToken::new();
            let task_seen = seen.clone(); let task_rotations = rotations.clone(); let task_held = held.clone(); let task_cancel = cancel.clone();
            let task_refresh_mode = refresh_mode.clone(); let task_refresh_entered = refresh_entered.clone(); let task_refresh_release = refresh_release.clone();
            tokio::spawn(async move {
                loop {
                    let accepted = tokio::select! { _ = task_cancel.cancelled() => break, accepted = listener.accept() => accepted };
                    let Ok((stream, _)) = accepted else { break; };
                    let acceptor = acceptor.clone(); let seen = task_seen.clone(); let rotations = task_rotations.clone(); let held = task_held.clone(); let cancel = task_cancel.clone();
                    let refresh_mode = task_refresh_mode.clone(); let refresh_entered = task_refresh_entered.clone(); let refresh_release = task_refresh_release.clone();
                    tokio::spawn(async move {
                        let Ok(mut stream) = acceptor.accept(stream).await else { return; };
                        let mut bytes = Vec::new(); let mut buffer = [0; 4096];
                        let (end, length) = loop {
                            let count = stream.read(&mut buffer).await.unwrap_or(0);
                            if count == 0 || bytes.len() > 1024 * 1024 { return; }
                            bytes.extend_from_slice(&buffer[..count]);
                            if let Some(end) = bytes.windows(4).position(|window| window == b"\r\n\r\n") {
                                let header = String::from_utf8_lossy(&bytes[..end]);
                                let length = header.lines().filter_map(|line| line.split_once(':')).find(|(name, _)| name.eq_ignore_ascii_case("content-length")).and_then(|(_, value)| value.trim().parse::<usize>().ok()).unwrap_or(0);
                                break (end + 4, length);
                            }
                        };
                        while bytes.len() < end + length {
                            let count = stream.read(&mut buffer).await.unwrap_or(0); if count == 0 { return; }
                            bytes.extend_from_slice(&buffer[..count]);
                        }
                        let header = String::from_utf8_lossy(&bytes[..end]);
                        let target = header.lines().next().and_then(|line| line.split_ascii_whitespace().nth(1)).unwrap_or("").to_owned();
                        let bearer = header.lines().filter_map(|line| line.split_once(':')).find(|(name, _)| name.eq_ignore_ascii_case("authorization")).map(|(_, value)| value.trim().strip_prefix("Bearer ").unwrap_or("").to_owned()).unwrap_or_default();
                        seen.lock().push((target.clone(), bearer.clone()));
                        if target.ends_with("/hold") { held.notify_one(); cancel.cancelled().await; return; }
                        let body = if target.ends_with("/reject") { serde_json::json!({"message":"401 Unauthorized"}) } else if target == "/oauth/token" {
                            let form: BTreeMap<_, _> = url::form_urlencoded::parse(&bytes[end..end + length]).into_owned().collect();
                            assert!(form.get("client_id").is_some_and(|id| id == "fixture-native-public-app"));
                            assert!(!form.contains_key("client_secret") && bearer.is_empty());
                            assert_eq!(form.get("redirect_uri").map(String::as_str), Some("http://127.0.0.1:12345/callback"));
                            match form.get("grant_type").map(String::as_str) {
                                Some("authorization_code") => {
                                    assert!(form.get("code_verifier").is_some_and(|value| !value.is_empty()));
                                    let reconnect = match form.get("code").map(String::as_str) {
                                        Some("fleet-initial-code") => false,
                                        Some("fleet-reconnect-code") => true,
                                        _ => panic!("unexpected authorization code"),
                                    };
                                    serde_json::json!({"access_token":if reconnect {ROTATED} else {BOB},"refresh_token":if reconnect {NEXT_REFRESH} else {REFRESH},"token_type":"Bearer","expires_in":15})
                                }
                                Some("refresh_token") => {
                                    assert!(form.get("refresh_token").is_some_and(|token| token == REFRESH || token == NEXT_REFRESH));
                                    rotations.fetch_add(1, Ordering::SeqCst);
                                    let mode = refresh_mode.load(Ordering::SeqCst);
                                    refresh_entered.notify_one();
                                    if mode != 0 {
                                        tokio::select! { _ = cancel.cancelled() => return, _ = refresh_release.notified() => {} }
                                    }
                                    // The provider consumed the refresh but the TLS response is lost.
                                    if mode == 2 { return; }
                                    serde_json::json!({"access_token":ROTATED,"refresh_token":NEXT_REFRESH,"token_type":"Bearer","expires_in":7200})
                                }
                                _ => panic!("unexpected OAuth grant type"),
                            }
                        } else if target == "/oauth/token/info" {
                            assert!(header.starts_with("GET "));
                            assert!(!bearer.is_empty());
                            let id = if bearer == ALICE { 101 } else if bearer == PRIVATE { 303 } else { 202 };
                            serde_json::json!({"resource_owner_id":id,"scope":["api"]})
                        } else if target.ends_with("/personal_access_tokens/self") {
                            let id = if bearer == ALICE { 101 } else if bearer == PRIVATE { 303 } else { 202 };
                            serde_json::json!({"id":id,"user_id":id,"active":true,"revoked":false,"scopes":["api"]})
                        } else if target.ends_with("/user") {
                            let (id, username) = if bearer == ALICE { (101, "alice") } else if bearer == PRIVATE { (303, "private") } else { (202, "bob") };
                            serde_json::json!({"id":id,"username":username})
                        } else { serde_json::json!({"ok":true}) };
                        let body = serde_json::to_vec(&body).unwrap();
                        let status = if target.ends_with("/reject") { "401 Unauthorized" } else { "200 OK" };
                        let response = format!("HTTP/1.1 {status}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n", body.len());
                        if stream.write_all(response.as_bytes()).await.is_ok() { let _ = stream.write_all(&body).await; }
                    });
                }
            });
            Self { origin, pem, seen, rotations, held, refresh_mode, refresh_entered, refresh_release, cancel }
        }
        async fn oauth_account(&self, runtime: &Runtime, reconnect: Option<&ForgeAccountId>) -> NativeForgeAccount {
            use crate::forge_login::{ForgeLoginChallengeKind, ForgeLoginPhase, ForgeLoginRegistration, ForgeLoginRequest};
            let session = runtime.forge_logins.open_session(&CancellationToken::new()).unwrap();
            let controller = session.controller();
            let registration = crate::forge_gitlab_auth::GitlabRegistration {
                origin: self.origin.id.clone(), public_client_id: Zeroizing::new("fixture-native-public-app".into()),
                redirect_uri: Zeroizing::new("http://127.0.0.1:12345/callback".into()), scopes: vec!["api".into()],
            };
            let mut request = ForgeLoginRequest::new(self.origin.clone(), ForgeLoginRegistration::Gitlab(registration));
            request.reconnect = reconnect.cloned();
            let mut observer = runtime.forge_logins.begin(&controller, request).unwrap();
            tokio::time::timeout(Duration::from_secs(10), async {
                let mut submitted = false;
                loop {
                    let update = observer.current().unwrap();
                    match update.phase {
                        ForgeLoginPhase::Succeeded { account } => return runtime.forge_accounts().sync_account(&account).unwrap().unwrap(),
                        ForgeLoginPhase::Failed(error) => panic!("fleet OAuth acquisition failed: {error:?}"),
                        _ => {},
                    }
                    if !submitted && let Some(challenge) = update.challenge {
                        let ForgeLoginChallengeKind::GitlabPkce { authorization_url, redirect_uri } = &challenge.kind else { panic!("expected PKCE"); };
                        let url = url::Url::parse(authorization_url).unwrap();
                        let state = url.query_pairs().find(|(key, _)| key == "state").unwrap().1.into_owned();
                        let code = if reconnect.is_some() { "fleet-reconnect-code" } else { "fleet-initial-code" };
                        let query = url::form_urlencoded::Serializer::new(String::new()).append_pair("code", code).append_pair("state", &state).finish();
                        runtime.forge_logins.gitlab_callback(&controller, observer.id(), redirect_uri, Zeroizing::new(query)).unwrap();
                        submitted = true;
                    }
                    observer.changed().await.unwrap();
                }
            }).await.expect("owned fleet OAuth login must finish")
        }
    }

    type Routes = Arc<parking_lot::Mutex<BTreeMap<String, std::path::PathBuf>>>;

    // Same disposable Mesh routing as native_peer_tests: real control IPC,
    // MeshListener/RPC admission and Runtime workers, not an enrolled helper.
    struct MeshHarness {
        id: String,
        outbound: Arc<parking_lot::Mutex<Vec<String>>>,
        inbound: Arc<parking_lot::Mutex<Vec<String>>>,
        capture: Arc<parking_lot::Mutex<Vec<u8>>>,
        /// Outbound Mesh dials this node's helper accepted.
        dials: Arc<std::sync::atomic::AtomicUsize>,
        stop: CancellationToken,
        network: Arc<parking_lot::Mutex<CancellationToken>>,
        tasks: Vec<tokio::task::JoinHandle<()>>,
    }
    impl Drop for MeshHarness {
        fn drop(&mut self) {
            self.stop.cancel(); self.network.lock().cancel();
            for task in &self.tasks { task.abort(); }
        }
    }
    fn connect_mesh(a: &MeshHarness, b: &MeshHarness) {
        *a.outbound.lock() = vec![b.id.clone()]; *b.inbound.lock() = vec![a.id.clone()];
        *b.outbound.lock() = vec![a.id.clone()]; *a.inbound.lock() = vec![b.id.clone()];
    }

    fn runtime_node(dir: tempfile::TempDir, name: &str, routes: &Routes) -> (Node, Arc<Runtime>, MeshHarness) {
        let id = format!("{:x}", Sha256::digest(name.as_bytes()));
        let paths = crate::paths::ServerPaths::new(dir.path().join("srv"), dir.path().to_owned());
        paths.create().unwrap();
        let core = Arc::new(noli_core::Core::open(&paths.database()).unwrap());
        let hub = crate::hub::Hub::install(&core).unwrap();
        let secrets = Arc::new(FileStore::new(paths.data.join("secrets.json")));
        let gateway = GatewayService::open_with_pricing_feed(&paths.data, secrets.clone(), "http://127.0.0.1:0/pricing".into()).unwrap();
        let runtime = Runtime::with_factory_and_gateway(core.clone(), RuntimeConfig {
            identity: ServerIdentity { server_id: id.clone(), server_version: "native-fleet-fixture".into(), started_ms: 0 },
            data_dir: paths.data.clone(), host: noli_host::Host::local(), omp_path: None,
            launcher: Arc::new(noli_adapter_omp::LocalLauncher { binary: Some("/nonexistent/native-fleet-fixture".into()), path: None }),
            secrets, live: Arc::new(|_, _| panic!("forge credentials must not emit model events")),
        }, Arc::new(|_| panic!("forge credentials must not start an agent")), Some(gateway)).unwrap();
        let stop = CancellationToken::new();
        let auth = crate::auth::Authenticator::for_current_user(Arc::new(crate::auth::NoTokens)).unwrap();
        let shared = Arc::new(crate::rpc::Shared {
            runtime: runtime.clone(), core, hub,
            sessions: crate::rpc::Sessions::new(auth.tokens().clone()),
            descriptor: crate::descriptor(name, &auth), auth, inflight: Arc::default(),
            limits: noli_wire::Limits::DEFAULT, shutdown: stop.clone(),
        });
        let listener = crate::mesh::MeshListener::bind(&paths).unwrap();
        let mut tasks = vec![tokio::spawn(async move { crate::rpc::serve(listener, shared).await.unwrap(); })];
        routes.lock().insert(id.clone(), crate::mesh::ingress_path(&paths));
        let outbound = Arc::new(parking_lot::Mutex::new(Vec::new()));
        let inbound = Arc::new(parking_lot::Mutex::new(Vec::new()));
        let network = Arc::new(parking_lot::Mutex::new(CancellationToken::new()));
        let capture = Arc::new(parking_lot::Mutex::new(Vec::new()));
        let dials = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let control = crate::mesh::control_path(&paths);
        crate::mesh::remove_socket(&control);
        let helper_listener = UnixListener::bind(&control).unwrap();
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&control, std::fs::Permissions::from_mode(0o600)).unwrap();
        tasks.push(tokio::spawn(mesh_helper(helper_listener, id.clone(), routes.clone(), outbound.clone(), inbound.clone(), network.clone(), capture.clone(), dials.clone())));
        runtime.start_native_mesh(noli_mesh::MeshClient::new(control));
        runtime.gateway.attach_runtime(Arc::downgrade(&runtime));
        runtime.gateway.start_replica(Arc::downgrade(&runtime));
        let replica = runtime.gateway.replica().unwrap().clone();
        let sync = replica.secrets.get().unwrap().clone();
        let accounts = runtime.gateway.auth().unwrap().accounts.clone();
        (Node { dir, replica, sync, accounts, vault_reads: Arc::default(), vault_delete_failure: Arc::default() }, runtime, MeshHarness { id, outbound, inbound, capture, dials, stop, network, tasks })
    }

    #[allow(clippy::too_many_arguments)]
    async fn mesh_helper(listener: UnixListener, id: String, routes: Routes,
        outbound: Arc<parking_lot::Mutex<Vec<String>>>, inbound: Arc<parking_lot::Mutex<Vec<String>>>,
        network: Arc<parking_lot::Mutex<CancellationToken>>, capture: Arc<parking_lot::Mutex<Vec<u8>>>, dials: Arc<std::sync::atomic::AtomicUsize>) {
        while let Ok((stream, _)) = listener.accept().await {
            let (id, routes, outbound, inbound, capture, dials) = (id.clone(), routes.clone(), outbound.clone(), inbound.clone(), capture.clone(), dials.clone());
            let cancel = network.lock().child_token();
            tokio::spawn(async move {
                let mut stream = BufReader::new(stream); let mut line = String::new();
                if !matches!(stream.read_line(&mut line).await, Ok(n) if n > 0) { return; }
                let request: serde_json::Value = serde_json::from_str(&line).unwrap();
                if request["op"] == "status" {
                    let status = noli_mesh::MeshStatus {
                        enabled: true, state: "online".into(), auth_url: None, error: None,
                        instance_id: id.clone(), name: id.clone(), peers: vec![], pairings: vec![], context_api: 0,
                        servers: outbound.lock().iter().map(|peer| noli_mesh::PairedServer { instance_id: peer.clone(), peer_id: peer.clone(), name: peer.clone() }).collect(),
                        controllers: inbound.lock().iter().map(|peer| noli_mesh::Controller { controller_id: peer.clone(), name: peer.clone(), created_ms: 0, generation: String::new() }).collect(),
                    };
                    let _ = stream.get_mut().write_all(format!("{}\n", serde_json::json!({"ok":true,"value":status})).as_bytes()).await;
                    return;
                }
                if request["op"] != "dial" { return; }
                dials.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                let target = request["instance_id"].as_str().and_then(|peer| routes.lock().get(peer).cloned());
                let mut stream = stream.into_inner();
                let Some(target) = target else { let _ = stream.write_all(b"{\"ok\":false,\"error\":\"isolated peer offline\"}\n").await; return; };
                let Ok(mut peer) = UnixStream::connect(target).await else { return; };
                if peer.write_all(format!("{{\"version\":1,\"controller_id\":\"{id}\"}}\n").as_bytes()).await.is_err() { return; }
                if stream.write_all(b"{\"ok\":true,\"value\":null}\n").await.is_err() { return; }
                tokio::select! { _ = cancel.cancelled() => {}, _ = mesh_splice(stream, peer, capture) => {} }
            });
        }
    }
    async fn mesh_splice(a: UnixStream, b: UnixStream, capture: Arc<parking_lot::Mutex<Vec<u8>>>) {
        async fn copy(mut from: tokio::net::unix::OwnedReadHalf, mut to: tokio::net::unix::OwnedWriteHalf, capture: Arc<parking_lot::Mutex<Vec<u8>>>) {
            let mut bytes = [0; 16384];
            loop {
                match from.read(&mut bytes).await {
                    Ok(0) | Err(_) => { let _ = to.shutdown().await; return; }
                    Ok(n) => { capture.lock().extend_from_slice(&bytes[..n]); if to.write_all(&bytes[..n]).await.is_err() { return; } }
                }
            }
        }
        let (ar, aw) = a.into_split(); let (br, bw) = b.into_split();
        tokio::join!(copy(ar, bw, capture.clone()), copy(br, aw, capture));
    }
    async fn mesh_rpc(a: &Node, b: &Node, payload: GatewaySyncPayload) -> std::result::Result<GatewaySyncPayload, String> {
        let runtime = a.replica.runtime.upgrade().unwrap();
        let mesh = runtime.native_mesh.lock().clone().unwrap();
        let id = b.accounts.origin.to_string();
        let machine = noli_client::Machine { id: id.clone(), label: id.clone(), name_override: None, hostname: None,
            transport: noli_client::TransportSpec::Mesh { instance_id: id.clone() } };
        let connection = noli_client::ServerConnection::start(machine, Arc::new(noli_client::MeshTunnel::new(mesh, id)),
            noli_client::ConnectOptions::new(noli_wire::ClientInfo { name: "Native forge fleet qualification".into(), version: crate::SERVER_VERSION.into(), device: a.accounts.origin.to_string(), kind: None }));
        let response = tokio::time::timeout(Duration::from_secs(10), connection.call(UiCommand::GatewaySync { payload }, None)).await;
        connection.shutdown().await;
        match response {
            Ok(Ok(UiCommandResult::GatewaySync(payload))) => Ok(payload),
            Ok(other) => Err(format!("mesh RPC rejected: {other:?}")),
            Err(_) => Err("mesh RPC timed out".into()),
        }
    }
    async fn exchange_ops(a: &Node, b: &Node) {
        for turn in 0..3 {
            let payload = if turn == 0 { a.replica.handshake(b.accounts.origin.to_string()).await.unwrap() }
                else { a.replica.outgoing(b.accounts.origin.to_string()).await.unwrap() };
            let response = mesh_rpc(a, b, GatewaySyncPayload(serde_json::to_value(payload).unwrap())).await.unwrap();
            a.replica.receive(b.accounts.origin.to_string(), serde_json::from_value(response.0).unwrap()).await.unwrap();
        }
    }
    async fn exchange(a: &Node, b: &Node) {
        exchange_ops(a, b).await;
        a.replica.apply_pending().await.unwrap(); b.replica.apply_pending().await.unwrap();
    }

    async fn pair(a: &Node, b: &Node) {
        // Mesh pairing bootstraps the distinct Gateway membership. Native
        // settings authorization alone must not stand in for credential grants.
        for (sender, receiver) in [(a, b), (b, a)] {
            let payload = serde_json::to_value(sender.replica.bootstrap().await.unwrap()).unwrap();
            mesh_rpc(sender, receiver, GatewaySyncPayload(payload)).await.unwrap();
        }
        a.sync.tick().await.unwrap(); b.sync.tick().await.unwrap();
        exchange(a, b).await;
        a.sync.tick().await.unwrap(); b.sync.tick().await.unwrap();
        exchange(a, b).await;
    }

    fn stored_secret(node: &Node, id: &ForgeAccountId) -> Option<ForgeSecret> {
        FileStore::new(node.dir.path().join("secrets.json")).get(&format!("forge.account.{}", id.0)).unwrap().map(|value| ForgeSecret::decode(&value).unwrap())
    }

    /// No file under `path` but the SecretStore holds a plaintext canary.
    /// Callers scan only after `Runtime::shutdown`, which leaves the data
    /// directory settled, so a listed file that's gone before it's read fails
    /// too: something still writes there.
    fn no_canaries(path: &std::path::Path) {
        for entry in std::fs::read_dir(path).unwrap() {
            let entry = entry.unwrap();
            let file = entry.path();
            let kind = entry.file_type().unwrap();
            if kind.is_dir() { no_canaries(&file); continue; }
            if !kind.is_file() { continue; }
            if entry.file_name() == "secrets.json" || entry.file_name().to_string_lossy().ends_with(".lock") { continue; }
            let bytes = std::fs::read(&file).unwrap_or_else(|error| panic!("{} changed under the scan after shutdown: {error}", file.display()));
            for canary in [ALICE, BOB, PRIVATE, REFRESH, ROTATED, NEXT_REFRESH] {
                assert!(!bytes.windows(canary.len()).any(|bytes| bytes == canary.as_bytes()), "credential escaped SecretStore into {}", file.display());
            }
        }
    }

    fn label(context: &ForgeCacheContext) -> ForgeResource {
        ForgeResource { handle: ForgeResourceHandle { origin: context.repository.origin.clone(), account: context.account.clone(), repository: context.repository.id.clone(), kind: ForgeResourceKind::Label, resource: ForgeResourceId::Gitlab { id: "33".into(), number: None }, web_url: format!("{}/group/project/-/labels/33", context.repository.origin.0) },
            data: ForgeResourceData::Label(LabelResource { name: "private fleet label".into(), description: None, color: "#123456".into(), extension: ForgeExtension::Gitlab(GitlabLabel { text_color: "#ffffff".into(), priority: None, is_project_label: true, archived: false }) }) }
    }

    #[tokio::test]
    async fn real_runtime_credential_recovery_reuses_retained_peer_connection() {
        let routes = Routes::default();
        let (a, _runtime_a, mesh_a) = runtime_node(tempfile::tempdir().unwrap(), "recovery-reuse-a", &routes);
        let (b, _runtime_b, mesh_b) = runtime_node(tempfile::tempdir().unwrap(), "recovery-reuse-b", &routes);
        connect_mesh(&mesh_a, &mesh_b);
        pair(&a, &b).await;
        let peer = b.accounts.origin.to_string();
        a.replica.pull_secrets().await.unwrap();
        // Wait for a stable retained session (the replica worker's, or the one
        // recovery retained), connected and unchanged for a while.
        let retained = tokio::time::timeout(Duration::from_secs(10), async {
            loop {
                let current = a.replica.retained_peers.lock().get(&peer).cloned();
                if let Some(current) = current
                    && matches!(current.connection.state(), noli_client::ConnectionState::Connected { .. })
                {
                    tokio::time::sleep(Duration::from_millis(300)).await;
                    let after = a.replica.retained_peers.lock().get(&peer).cloned();
                    if after.is_some_and(|after| Arc::ptr_eq(&after.connection, &current.connection)) { break current; }
                }
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
        }).await.expect("a retained peer connection");
        let dials = mesh_a.dials.load(Ordering::SeqCst);
        for _ in 0..3 {
            a.replica.pull_secrets().await.unwrap();
        }
        assert_eq!(mesh_a.dials.load(Ordering::SeqCst), dials, "credential recovery must not dial a new connection per call");
        let after = a.replica.retained_peers.lock().get(&peer).cloned().unwrap();
        assert!(Arc::ptr_eq(&after.connection, &retained.connection));
        assert!(!after.lifetime.is_cancelled());
    }

    #[tokio::test]
    async fn real_runtime_forge_fleet_scope_withdrawal_reenable_and_logout() {
        let fixture = Fixture::start().await;
        let routes = Routes::default();
        let (a, runtime_a, mesh_a) = runtime_node(tempfile::tempdir().unwrap(), "native-fleet-a", &routes);
        let (b, runtime_b, mesh_b) = runtime_node(tempfile::tempdir().unwrap(), "native-fleet-b", &routes);
        assert!(mesh_rpc(&a, &b, GatewaySyncPayload(serde_json::to_value(a.replica.bootstrap().await.unwrap()).unwrap())).await.is_err(), "unpaired RPC must not be admitted");
        connect_mesh(&mesh_a, &mesh_b);
        pair(&a, &b).await;
        runtime_a.register_forge_ca_policy(fixture.pem.as_bytes()).unwrap();
        runtime_a.configure_forge_origin(&fixture.origin).unwrap();
        let service_a = runtime_a.forge_accounts(); let service_b = runtime_b.forge_accounts(); let cancel = CancellationToken::new();
        let alice = service_a.connect_token(&fixture.origin.id, Zeroizing::new(ALICE.into()), ForgeCredentialScope::default(), &cancel).await.unwrap();
        let bob = service_a.connect_token(&fixture.origin.id, Zeroizing::new(BOB.into()), ForgeCredentialScope::Fleet, &cancel).await.unwrap();
        let private = service_a.connect_token(&fixture.origin.id, Zeroizing::new(PRIVATE.into()), ForgeCredentialScope::ThisMachine, &cancel).await.unwrap();
        exchange(&a, &b).await; b.sync.tick().await.unwrap();
        assert!(service_b.sync_account(&private.id).unwrap().is_none());
        assert!(stored_secret(&b, &alice.id).is_some()); assert!(stored_secret(&b, &bob.id).is_some());
        assert_eq!(service_b.sync_account(&alice.id).unwrap().unwrap().source_machine.as_deref(), Some(a.accounts.origin.as_str()));
        let repository = ForgeRepositoryRef { origin: fixture.origin.id.clone(), id: StableRepositoryId::Gitlab { project_id: "17".into() } };
        assert!(service_b.client_for_repository(&repository).await.is_err());
        service_b.bind_repository(&repository, &alice.id).unwrap();
        let client_b = service_b.client_for_repository(&repository).await.unwrap();
        client_b.request(ApiRequest::get("selected-alice"), &cancel).await.unwrap();
        service_b.client_for_origin(&fixture.origin.id, &bob.id).await.unwrap().request(ApiRequest::get("selected-bob"), &cancel).await.unwrap();
        assert!(fixture.seen.lock().iter().any(|(path, token)| path.ends_with("selected-alice") && token == ALICE));
        assert!(fixture.seen.lock().iter().any(|(path, token)| path.ends_with("selected-bob") && token == BOB));
        let expiring = service_a.client_for_origin(&fixture.origin.id, &bob.id).await.unwrap();
        assert!(matches!(expiring.request(ApiRequest::get("reject"), &cancel).await, Err(ForgeError::Auth(_))));
        assert_eq!(service_a.sync_account(&bob.id).unwrap().unwrap().state, ForgeAccountState::NeedsSignIn);
        service_a.set_scope(&bob.id, ForgeCredentialScope::ThisMachine).await.unwrap();
        let acquisition = service_a.prepare_acquired(&fixture.origin.id, ForgeCredentialScope::ThisMachine, Some(&bob.id)).unwrap();
        a.sync.observe_leases().await.unwrap();
        service_a.ensure_acquisition_current(&acquisition).expect("observing the same withdrawal must not cancel a new private reconnect");
        let replacement = service_a.reconnect_token(&bob.id, Zeroizing::new(ROTATED.into()), &cancel).await.unwrap();
        assert_eq!(replacement.scope, ForgeCredentialScope::ThisMachine);
        let private_client = service_a.client_for_origin(&fixture.origin.id, &bob.id).await.unwrap();
        a.sync.observe_leases().await.unwrap();
        private_client.request(ApiRequest::get("private-replacement"), &cancel).await.unwrap();
        exchange(&a, &b).await; b.sync.tick().await.unwrap();
        assert!(stored_secret(&b, &bob.id).is_none(), "the replacement must not be exported before switching to private scope");

        service_b.set_scope(&alice.id, ForgeCredentialScope::ThisMachine).await.unwrap();
        exchange(&b, &a).await; a.sync.tick().await.unwrap(); b.sync.tick().await.unwrap();
        assert!(stored_secret(&a, &alice.id).is_none()); assert!(stored_secret(&b, &alice.id).is_some());
        assert!(client_b.ensure_current().await.is_err());
        let local = service_b.sync_account(&alice.id).unwrap().unwrap();
        assert_eq!(local.source_machine.as_deref(), Some(a.accounts.origin.as_str()));
        assert_eq!(local.scope, ForgeCredentialScope::ThisMachine);
        assert!(service_a.client_for_origin(&fixture.origin.id, &alice.id).await.is_err());
        service_b.set_scope(&alice.id, ForgeCredentialScope::Fleet).await.unwrap();
        exchange(&b, &a).await; a.sync.tick().await.unwrap();
        assert!(stored_secret(&a, &alice.id).is_some());
        assert_eq!(service_a.sync_account(&alice.id).unwrap().unwrap().source_machine.as_deref(), Some(a.accounts.origin.as_str()));
        let restored = service_a.client_for_origin(&fixture.origin.id, &alice.id).await.unwrap();
        let other = service_a.client_for_origin(&fixture.origin.id, &bob.id).await.unwrap();
        let context = restored.cache_context(&repository).await.unwrap(); let other_context = other.cache_context(&repository).await.unwrap();
        let resource = label(&context); let other_resource = label(&other_context);
        service_a.resource_cache().store_200(&context, resource.clone(), 1, ForgeValidators::default()).unwrap();
        service_a.resource_cache().store_200(&other_context, other_resource.clone(), 1, ForgeValidators::default()).unwrap();
        let mutation_client = restored.clone();
        let mutation = tokio::spawn(async move { mutation_client.request(ApiRequest::mutation(MutationMethod::Post, "hold", Some(b"{}".to_vec())), &CancellationToken::new()).await });
        tokio::time::timeout(Duration::from_secs(5), fixture.held.notified()).await.unwrap();
        service_b.logout(&alice.id).await.unwrap();
        receive_only(&a, &b).await;
        assert!(matches!(tokio::time::timeout(Duration::from_secs(3), mutation).await.unwrap().unwrap(), Err(ForgeError::UnknownOutcome(_))));
        a.sync.tick().await.unwrap();
        assert!(stored_secret(&a, &alice.id).is_none() && stored_secret(&b, &alice.id).is_none());
        assert!(service_a.resource_cache().read(&context, &resource.handle, true).is_err());
        assert!(service_a.resource_cache().read(&other_context, &other_resource.handle, true).unwrap().is_some());
        assert!(service_a.client_for_origin(&fixture.origin.id, &alice.id).await.is_err());
        assert!(service_a.client_for_origin(&fixture.origin.id, &bob.id).await.is_ok());
        let public = serde_json::to_string(&service_a.connections().unwrap()).unwrap();
        assert!(![ALICE, BOB, PRIVATE, ROTATED, REFRESH, NEXT_REFRESH].iter().any(|canary| public.contains(canary)));
        for mesh in [&mesh_a, &mesh_b] {
            let wire = mesh.capture.lock(); assert!(!wire.is_empty());
            for token in [ALICE, BOB, PRIVATE, ROTATED] { assert!(!wire.windows(token.len()).any(|bytes| bytes == token.as_bytes())); }
        }
        let route = routes.lock().remove(&mesh_b.id).unwrap();
        mesh_a.network.lock().cancel();
        assert!(mesh_rpc(&a, &b, GatewaySyncPayload(serde_json::to_value(a.replica.bootstrap().await.unwrap()).unwrap())).await.is_err(), "offline peer must not be admitted");
        routes.lock().insert(mesh_b.id.clone(), route);
        runtime_a.shutdown().await; runtime_b.shutdown().await;
        no_canaries(a.dir.path()); no_canaries(b.dir.path());
        println!("FORGE_FLEET_RUNTIME_OK: two real Runtime/SecretStore instances; TLS native account validation; encrypted grants/leases; two isolated actors; local exception; original-holder provenance; withdrawal/reenable; dispatched mutation UnknownOutcome; owned secret deletion and real conditional cache purge; no model execution or plaintext canaries");
    }

    #[tokio::test]
    async fn real_runtime_forge_fleet_single_flight_rotation_and_restart() {
        let fixture = Fixture::start().await;
        let routes = Routes::default();
        let (a, runtime_a, mesh_a) = runtime_node(tempfile::tempdir().unwrap(), "native-renew-a", &routes);
        let (b, runtime_b, mesh_b) = runtime_node(tempfile::tempdir().unwrap(), "native-renew-b", &routes);
        connect_mesh(&mesh_a, &mesh_b);
        pair(&a, &b).await;
        // This test drives renewal from requests; the lease holder's own renewal
        // ahead of expiry is covered by `real_runtime_forge_fleet_holder_renews_before_recipient_copy_expires`.
        a.sync.set_forge_renewal_paused_for_test(true); b.sync.set_forge_renewal_paused_for_test(true);
        runtime_a.register_forge_ca_policy(fixture.pem.as_bytes()).unwrap(); runtime_a.configure_forge_origin(&fixture.origin).unwrap();
        let service_a = runtime_a.forge_accounts();
        let account = fixture.oauth_account(&runtime_a, None).await;
        let oauth = account.clone();
        assert_eq!(account.method, ForgeAuthMethod::OAuth);
        assert!(stored_secret(&a, &account.id).unwrap().gitlab_scopes_verified);
        fixture.refresh_mode.store(1, Ordering::SeqCst);
        exchange(&a, &b).await; b.sync.tick().await.unwrap();
        let client = service_a.client_for_origin(&fixture.origin.id, &account.id).await.unwrap();
        let mut requests = tokio::task::JoinSet::new(); let mut first = None;
        for index in 0..20 {
            let client = client.clone(); let task = requests.spawn(async move { client.request(ApiRequest::get("renewed"), &CancellationToken::new()).await });
            if index == 0 { first = Some(task); }
        }
        tokio::time::timeout(Duration::from_secs(5), fixture.refresh_entered.notified()).await.unwrap();
        first.unwrap().abort();
        fixture.refresh_release.notify_one();
        let mut abandoned = 0;
        while let Some(result) = requests.join_next().await {
            match result { Ok(result) => { result.unwrap(); }, Err(error) if error.is_cancelled() => abandoned += 1, Err(error) => panic!("request task failed: {error}") }
        }
        assert_eq!(abandoned, 1); assert_eq!(fixture.rotations.load(Ordering::SeqCst), 1);
        client.request(ApiRequest::get("renewed"), &CancellationToken::new()).await.unwrap();
        assert_eq!(client.authorization_generation(), oauth.authorization_generation);
        exchange(&a, &b).await; b.sync.tick().await.unwrap();
        let copied = stored_secret(&b, &account.id).unwrap(); assert_eq!(copied.revision, 2); assert!(!copied.refresh_pending);
        assert!(copied.access.as_str() == ROTATED && copied.refresh.as_deref().is_some_and(|token| token.as_str() == NEXT_REFRESH));
        runtime_b.forge_accounts().client_for_origin(&fixture.origin.id, &account.id).await.unwrap().request(ApiRequest::get("peer-renewed"), &CancellationToken::new()).await.unwrap();
        let namespace = AccountId::new(sync::seal::forge_account_id(&account.id.0));
        let old_epoch = a.head(&namespace).await.version.epoch;
        b.takeover(&namespace, old_epoch + 1).await; receive_only(&a, &b).await;
        let expected = stored_secret(&a, &account.id).unwrap();
        let mut stale = expected.clone(); stale.revision += 1;
        let stale_commit = ForgeSecretSync::commit_refresh(&*a.sync, &oauth, &fixture.origin, old_epoch, &expected.encode().unwrap(), &stale.encode().unwrap()).await;
        assert!(!matches!(stale_commit, Ok(true)), "an old refresh lease must not commit");
        assert_eq!(stored_secret(&a, &account.id).unwrap().revision, 2);
        let Node { dir, replica, sync, accounts, .. } = b;
        runtime_b.shutdown().await; drop(mesh_b); drop(runtime_b); drop(replica); drop(sync); drop(accounts);
        let (b, restarted, mesh_b) = runtime_node(dir, "native-renew-b", &routes); b.sync.set_forge_renewal_paused_for_test(true); connect_mesh(&mesh_a, &mesh_b); b.sync.tick().await.unwrap();
        restarted.forge_accounts().client_for_origin(&fixture.origin.id, &account.id).await.unwrap().request(ApiRequest::get("restart-renewed"), &CancellationToken::new()).await.unwrap();
        assert_eq!(fixture.rotations.load(Ordering::SeqCst), 1);
        // Reconnect through the owned PKCE flow with a short-lived provider grant,
        // rather than fabricating expiry or pending bytes in the SecretStore.
        let renewed = fixture.oauth_account(&restarted, Some(&account.id)).await;
        assert_eq!(renewed.id, account.id);
        exchange(&b, &a).await; a.sync.tick().await.unwrap();
        let peer_client = service_a.client_for_origin(&fixture.origin.id, &account.id).await.unwrap();
        let refreshing = restarted.forge_accounts().client_for_origin(&fixture.origin.id, &account.id).await.unwrap();
        fixture.refresh_mode.store(2, Ordering::SeqCst);
        let uncertain = tokio::spawn(async move { refreshing.request(ApiRequest::get("uncertain-renewal"), &CancellationToken::new()).await });
        tokio::time::timeout(Duration::from_secs(5), fixture.refresh_entered.notified()).await.unwrap();
        assert!(stored_secret(&b, &account.id).unwrap().refresh_pending, "dispatch must follow the durable marker");
        exchange(&b, &a).await; a.sync.tick().await.unwrap();
        assert!(stored_secret(&a, &account.id).unwrap().refresh_pending, "the signed pending envelope must reach the peer before rejection");
        assert!(peer_client.request(ApiRequest::get("peer-must-not-replay"), &CancellationToken::new()).await.is_err());
        fixture.refresh_release.notify_one();
        assert!(matches!(uncertain.await.unwrap(), Err(ForgeError::UnknownOutcome(_))));
        assert_eq!(fixture.rotations.load(Ordering::SeqCst), 2);
        assert!(stored_secret(&b, &account.id).unwrap().refresh_pending);
        let Node { dir, replica, sync, accounts, .. } = b;
        restarted.shutdown().await; drop(mesh_b); drop(restarted); drop(replica); drop(sync); drop(accounts);
        let (b, restarted, mesh_b) = runtime_node(dir, "native-renew-b", &routes); connect_mesh(&mesh_a, &mesh_b); b.sync.tick().await.unwrap();
        assert!(stored_secret(&b, &account.id).unwrap().refresh_pending, "restart must retain the consumed grant's durable marker");
        assert_eq!(restarted.forge_accounts().sync_account(&account.id).unwrap().unwrap().state, ForgeAccountState::NeedsSignIn);
        assert!(restarted.forge_accounts().client_for_origin(&fixture.origin.id, &account.id).await.is_err());
        exchange(&b, &a).await; a.sync.tick().await.unwrap();
        assert!(stored_secret(&a, &account.id).unwrap().refresh_pending, "the peer retains its authenticated uncertain marker");
        assert_eq!(service_a.sync_account(&account.id).unwrap().unwrap().state, ForgeAccountState::NeedsSignIn);
        a.sync.observe_leases().await.unwrap();
        assert!(!ForgeSecretSync::may_access(&*a.sync, &renewed), "the current lease holder's signed rejection must fence peer admission");
        assert!(service_a.client_for_origin(&fixture.origin.id, &account.id).await.is_err());
        assert!(client.request(ApiRequest::get("old-authorization-must-not-replay"), &CancellationToken::new()).await.is_err());
        assert_eq!(fixture.rotations.load(Ordering::SeqCst), 2, "restart and peer rejection must not dispatch another refresh");
        let public = serde_json::to_string(&restarted.forge_accounts().connections().unwrap()).unwrap();
        assert!(![ALICE, BOB, PRIVATE, ROTATED, REFRESH, NEXT_REFRESH].iter().any(|canary| public.contains(canary)));
        for mesh in [&mesh_a, &mesh_b] {
            let wire = mesh.capture.lock(); assert!(!wire.is_empty());
            for token in [BOB, ROTATED, REFRESH, NEXT_REFRESH] { assert!(!wire.windows(token.len()).any(|bytes| bytes == token.as_bytes())); }
        }
        runtime_a.shutdown().await; restarted.shutdown().await;
        no_canaries(a.dir.path()); no_canaries(b.dir.path());
        println!("FORGE_FLEET_RENEWAL_OK: owned PKCE acquisition and TLS OAuth rotation; 20 concurrent callers with one abandoned; exactly one detached successful refresh; encrypted pending/completed revisions; recipient uses rotated grant; unchanged authorization budget identity; genuine lost-response refresh retains its durable marker across restart without replay; authoritative peer rejection; no plaintext canaries");
    }

    /// The 2026-10-27 outage: a recipient's copy reached expiry while the lease
    /// holder had not renewed, and every forge call failed with a non-retryable
    /// auth error. Against a holder that cannot be asked (an older peer), the
    /// recipient now gets a retryable error without sending anything, and the
    /// holder renews from maintenance alone, before expiry.
    #[tokio::test]
    async fn real_runtime_forge_fleet_holder_renews_before_recipient_copy_expires() {
        let fixture = Fixture::start().await;
        let routes = Routes::default();
        let (a, runtime_a, mesh_a) = runtime_node(tempfile::tempdir().unwrap(), "native-ahead-a", &routes);
        let (b, runtime_b, mesh_b) = runtime_node(tempfile::tempdir().unwrap(), "native-ahead-b", &routes);
        connect_mesh(&mesh_a, &mesh_b);
        pair(&a, &b).await;
        // Hold the holder's maintenance renewal until the recipient has observed the gap.
        a.sync.set_forge_renewal_paused_for_test(true); b.sync.set_forge_renewal_paused_for_test(true);
        a.replica.forge_renewal_disabled.store(true, Ordering::SeqCst);
        runtime_a.register_forge_ca_policy(fixture.pem.as_bytes()).unwrap(); runtime_a.configure_forge_origin(&fixture.origin).unwrap();
        // The owned PKCE grant lives 15 s: inside the window where requests renew first.
        let account = fixture.oauth_account(&runtime_a, None).await;
        exchange(&a, &b).await; b.sync.tick().await.unwrap();
        let service_b = runtime_b.forge_accounts();
        let recipient = service_b.client_for_origin(&fixture.origin.id, &account.id).await.unwrap();
        let error = recipient.request(ApiRequest::get("recipient-waits"), &CancellationToken::new()).await.unwrap_err();
        assert!(matches!(error, ForgeError::Unavailable(_)), "the recipient must wait for the lease holder: {error:?}");
        assert!(matches!(crate::runtime::Failure::forge(error).to_ui("fixture").retry, Retry::After { .. }), "a lease wait is retryable");
        assert!(!fixture.seen.lock().iter().any(|(path, _)| path.ends_with("recipient-waits")), "nothing reaches the provider without a usable credential");
        assert_eq!(fixture.rotations.load(Ordering::SeqCst), 0, "only the lease holder rotates");
        assert!(service_b.renewal_failure(&account.id).is_some(), "status must see the failing renewal");

        // No request on the holder: its idle maintenance renews and publishes.
        a.sync.set_forge_renewal_paused_for_test(false);
        assert!(a.sync.idle_due(), "a held credential past its renewal point wakes idle maintenance");
        a.sync.tick().await.unwrap();
        tokio::time::timeout(Duration::from_secs(10), async {
            while !stored_secret(&a, &account.id).is_some_and(|secret| secret.access.as_str() == ROTATED && !secret.refresh_pending) {
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
        }).await.expect("the lease holder renews ahead of expiry from maintenance");
        exchange(&a, &b).await; b.sync.tick().await.unwrap();
        assert!(service_b.renewal_failure(&account.id).is_none(), "the holder's replacement clears the failure");
        service_b.client_for_origin(&fixture.origin.id, &account.id).await.unwrap()
            .request(ApiRequest::get("recipient-renewed"), &CancellationToken::new()).await.unwrap();
        assert!(fixture.seen.lock().iter().any(|(path, token)| path.ends_with("recipient-renewed") && token == ROTATED));
        assert_eq!(fixture.rotations.load(Ordering::SeqCst), 1);
        // The replacement's renewal point is 60% into its two hours: nothing is due now.
        a.sync.tick().await.unwrap();
        assert!(!a.sync.idle_due(), "a fresh credential leaves idle maintenance idle");
        assert_eq!(fixture.rotations.load(Ordering::SeqCst), 1);
        runtime_a.shutdown().await; runtime_b.shutdown().await;
        drop((mesh_a, mesh_b));
    }

    /// A recipient whose copy is expiring asks the lease holder; a holder that can
    /// reach the forge renews at once, without a request of its own.
    #[tokio::test]
    async fn real_runtime_forge_fleet_reachable_holder_renews_when_asked() {
        let fixture = Fixture::start().await;
        let routes = Routes::default();
        let (a, runtime_a, mesh_a) = runtime_node(tempfile::tempdir().unwrap(), "native-asked-a", &routes);
        let (b, runtime_b, mesh_b) = runtime_node(tempfile::tempdir().unwrap(), "native-asked-b", &routes);
        connect_mesh(&mesh_a, &mesh_b);
        pair(&a, &b).await;
        a.sync.set_forge_renewal_paused_for_test(true); b.sync.set_forge_renewal_paused_for_test(true);
        runtime_a.register_forge_ca_policy(fixture.pem.as_bytes()).unwrap(); runtime_a.configure_forge_origin(&fixture.origin).unwrap();
        let account = fixture.oauth_account(&runtime_a, None).await;
        exchange(&a, &b).await; b.sync.tick().await.unwrap();
        let service_b = runtime_b.forge_accounts();
        let error = service_b.client_for_origin(&fixture.origin.id, &account.id).await.unwrap()
            .request(ApiRequest::get("recipient-asks"), &CancellationToken::new()).await.unwrap_err();
        assert!(matches!(error, ForgeError::Unavailable(_)), "the holder renews while the recipient waits: {error:?}");
        tokio::time::timeout(Duration::from_secs(10), async {
            while !stored_secret(&a, &account.id).is_some_and(|secret| secret.access.as_str() == ROTATED && !secret.refresh_pending) {
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
        }).await.expect("the asked holder renews");
        exchange(&a, &b).await; b.sync.tick().await.unwrap();
        service_b.client_for_origin(&fixture.origin.id, &account.id).await.unwrap()
            .request(ApiRequest::get("recipient-renewed"), &CancellationToken::new()).await.unwrap();
        assert!(fixture.seen.lock().iter().any(|(path, token)| path.ends_with("recipient-renewed") && token == ROTATED));
        assert_eq!(fixture.rotations.load(Ordering::SeqCst), 1);
        let namespace = AccountId::new(sync::seal::forge_account_id(&account.id.0));
        assert_eq!(b.head(&namespace).await.author, a.accounts.origin.to_string(), "the holder renewed under its own lease");
        runtime_a.shutdown().await; runtime_b.shutdown().await;
        drop((mesh_a, mesh_b));
    }

    /// A lease holder that cannot reach the forge hands the renewal right to the
    /// recipient that asked. That machine claims the next epoch and renews within
    /// its own request; the replacement reaches the holder through credential sync.
    #[tokio::test]
    async fn real_runtime_forge_fleet_holder_without_forge_access_hands_renewal_to_a_peer() {
        let fixture = Fixture::start().await;
        let routes = Routes::default();
        let (a, runtime_a, mesh_a) = runtime_node(tempfile::tempdir().unwrap(), "native-handoff-a", &routes);
        let (b, runtime_b, mesh_b) = runtime_node(tempfile::tempdir().unwrap(), "native-handoff-b", &routes);
        connect_mesh(&mesh_a, &mesh_b);
        pair(&a, &b).await;
        a.sync.set_forge_renewal_paused_for_test(true); b.sync.set_forge_renewal_paused_for_test(true);
        runtime_a.register_forge_ca_policy(fixture.pem.as_bytes()).unwrap(); runtime_a.configure_forge_origin(&fixture.origin).unwrap();
        let account = fixture.oauth_account(&runtime_a, None).await;
        runtime_a.forge_accounts().set_unreachable_for_test(&fixture.origin.id, true);
        exchange(&a, &b).await; b.sync.tick().await.unwrap();
        let namespace = AccountId::new(sync::seal::forge_account_id(&account.id.0));
        let epoch = a.head(&namespace).await.version.epoch;
        runtime_b.forge_accounts().client_for_origin(&fixture.origin.id, &account.id).await.unwrap()
            .request(ApiRequest::get("peer-renewed"), &CancellationToken::new()).await.unwrap();
        assert!(fixture.seen.lock().iter().any(|(path, token)| path.ends_with("peer-renewed") && token == ROTATED));
        assert_eq!(fixture.rotations.load(Ordering::SeqCst), 1);
        exchange(&b, &a).await; a.sync.tick().await.unwrap();
        let head = a.head(&namespace).await;
        assert_eq!((head.author, head.version.epoch), (b.accounts.origin.to_string(), epoch + 1), "the asking machine renewed under the next epoch");
        assert!(stored_secret(&a, &account.id).is_some_and(|secret| secret.access.as_str() == ROTATED && !secret.refresh_pending), "the holder installs the peer's renewal");
        runtime_a.shutdown().await; runtime_b.shutdown().await;
        drop((mesh_a, mesh_b));
    }

    /// A release answers only the machine it went to, refuses strangers and other
    /// epochs, and survives a restart: the holder never renews that epoch itself.
    #[tokio::test]
    async fn real_runtime_forge_fleet_lease_release_is_durable() {
        use super::super::super::secrets_sync::ForgeRenewalDecision;
        let fixture = Fixture::start().await;
        let routes = Routes::default();
        let (a, runtime_a, mesh_a) = runtime_node(tempfile::tempdir().unwrap(), "native-release-a", &routes);
        let (b, runtime_b, mesh_b) = runtime_node(tempfile::tempdir().unwrap(), "native-release-b", &routes);
        connect_mesh(&mesh_a, &mesh_b);
        pair(&a, &b).await;
        a.sync.set_forge_renewal_paused_for_test(true); b.sync.set_forge_renewal_paused_for_test(true);
        runtime_a.register_forge_ca_policy(fixture.pem.as_bytes()).unwrap(); runtime_a.configure_forge_origin(&fixture.origin).unwrap();
        let account = fixture.oauth_account(&runtime_a, None).await;
        exchange(&a, &b).await; b.sync.tick().await.unwrap();
        runtime_a.forge_accounts().set_unreachable_for_test(&fixture.origin.id, true);
        let namespace = AccountId::new(sync::seal::forge_account_id(&account.id.0));
        let epoch = a.head(&namespace).await.version.epoch;
        let requester = b.accounts.origin.to_string();
        assert_eq!(a.sync.renewal_request(&requester, namespace.as_str(), epoch + 1).await.unwrap(), ForgeRenewalDecision::Stale);
        assert!(a.sync.renewal_request("not-a-recipient", namespace.as_str(), epoch).await.is_err());
        for _ in 0..2 {
            assert_eq!(a.sync.renewal_request(&requester, namespace.as_str(), epoch).await.unwrap(), ForgeRenewalDecision::Released);
        }
        let Node { dir, replica, sync, accounts, .. } = a;
        runtime_a.shutdown().await; drop(mesh_a); drop(runtime_a); drop(replica); drop(sync); drop(accounts);
        let (a, runtime_a, mesh_a) = runtime_node(dir, "native-release-a", &routes);
        a.sync.set_forge_renewal_paused_for_test(true); connect_mesh(&mesh_a, &mesh_b); a.sync.tick().await.unwrap();
        // The forge is reachable again, yet the released epoch stays fenced.
        let error = runtime_a.forge_accounts().client_for_origin(&fixture.origin.id, &account.id).await.unwrap()
            .request(ApiRequest::get("released-holder"), &CancellationToken::new()).await.unwrap_err();
        assert!(matches!(error, ForgeError::Unavailable(_)), "{error:?}");
        assert_eq!(fixture.rotations.load(Ordering::SeqCst), 0);
        assert_eq!(a.sync.renewal_request(&requester, namespace.as_str(), epoch).await.unwrap(), ForgeRenewalDecision::Released);
        runtime_a.shutdown().await; runtime_b.shutdown().await;
        drop((mesh_a, mesh_b));
    }

    /// A renewal whose connection never opened spent nothing: the grant is
    /// restored instead of staying pending, which would demand a new sign-in.
    #[tokio::test]
    async fn real_runtime_forge_renewal_that_never_connects_keeps_the_grant() {
        let fixture = Fixture::start().await;
        let routes = Routes::default();
        let (a, runtime_a, mesh_a) = runtime_node(tempfile::tempdir().unwrap(), "native-unsent-a", &routes);
        let (b, runtime_b, mesh_b) = runtime_node(tempfile::tempdir().unwrap(), "native-unsent-b", &routes);
        connect_mesh(&mesh_a, &mesh_b);
        pair(&a, &b).await;
        a.sync.set_forge_renewal_paused_for_test(true); b.sync.set_forge_renewal_paused_for_test(true);
        runtime_a.register_forge_ca_policy(fixture.pem.as_bytes()).unwrap(); runtime_a.configure_forge_origin(&fixture.origin).unwrap();
        let account = fixture.oauth_account(&runtime_a, None).await;
        let service_a = runtime_a.forge_accounts();
        // A probe that just passed stands for 30 s; then the provider goes away.
        service_a.reachable(&fixture.origin.id).await.unwrap();
        fixture.cancel.cancel();
        let address = fixture.origin.id.0.trim_start_matches("https://").to_owned();
        tokio::time::timeout(Duration::from_secs(5), async {
            while tokio::net::TcpStream::connect(&address).await.is_ok() { tokio::time::sleep(Duration::from_millis(10)).await; }
        }).await.expect("the provider stops listening");
        let error = service_a.client_for_origin(&fixture.origin.id, &account.id).await.unwrap()
            .request(ApiRequest::get("never-sent"), &CancellationToken::new()).await.unwrap_err();
        assert!(matches!(error, ForgeError::Unavailable(_)), "{error:?}");
        let stored = stored_secret(&a, &account.id).unwrap();
        assert!(!stored.refresh_pending && stored.access.as_str() == BOB, "the unspent grant is restored");
        assert_eq!(service_a.sync_account(&account.id).unwrap().unwrap().state, ForgeAccountState::Ready, "no new sign-in is needed");
        runtime_a.shutdown().await; runtime_b.shutdown().await;
        drop((mesh_a, mesh_b));
    }

    #[tokio::test]
    async fn real_runtime_forge_fleet_logout_repairs_vault_and_withdrawal_failures_after_restart() {
        for vault_failure in [true, false] {
            let fixture = Fixture::start().await;
            let routes = Routes::default();
            let (a, runtime_a, mesh_a) = runtime_node(tempfile::tempdir().unwrap(), "native-cleanup-a", &routes);
            let (b, runtime_b, mesh_b) = runtime_node(tempfile::tempdir().unwrap(), "native-cleanup-b", &routes);
            connect_mesh(&mesh_a, &mesh_b); pair(&a, &b).await;
            runtime_a.register_forge_ca_policy(fixture.pem.as_bytes()).unwrap(); runtime_a.configure_forge_origin(&fixture.origin).unwrap();
            let service = runtime_a.forge_accounts();
            let account = service.connect_token(&fixture.origin.id, Zeroizing::new(ALICE.into()), ForgeCredentialScope::Fleet, &CancellationToken::new()).await.unwrap();
            exchange(&a, &b).await; b.sync.tick().await.unwrap();
            assert!(stored_secret(&b, &account.id).is_some());
            let client = service.client_for_origin(&fixture.origin.id, &account.id).await.unwrap();
            let repository = ForgeRepositoryRef { origin: fixture.origin.id.clone(), id: StableRepositoryId::Gitlab { project_id: "17".into() } };
            let context = client.cache_context(&repository).await.unwrap(); let resource = label(&context);
            service.resource_cache().store_200(&context, resource.clone(), 1, ForgeValidators::default()).unwrap();
            let secret_path = a.dir.path().join("secrets.json"); let backup = a.dir.path().join("faulted-vault.json");
            if vault_failure {
                std::fs::rename(&secret_path, &backup).unwrap(); std::fs::create_dir(&secret_path).unwrap();
            } else {
                a.replica.transaction(|db, _, _| {
                    db.execute_batch(&format!("CREATE TRIGGER reject_native_withdrawal BEFORE INSERT ON replica_ops WHEN NEW.domain='{}' AND json_extract(NEW.payload_json,'$.kind')='withdraw' AND json_extract(NEW.payload_json,'$.account_id') LIKE 'forge:%' BEGIN SELECT RAISE(FAIL,'injected native withdrawal failure'); END;", Domain::Secrets.as_str()))?;
                    Ok(())
                }).await.unwrap();
            }
            assert!(service.logout(&account.id).await.is_err(), "unfinished cleanup must not report success");
            assert_eq!(service.sync_account(&account.id).unwrap().unwrap().state, ForgeAccountState::Revoked);
            assert!(client.ensure_current().await.is_err());
            assert!(service.resource_cache().read(&context, &resource.handle, true).is_err());
            if vault_failure {
                assert!(FileStore::new(backup.clone()).get(&format!("forge.account.{}", account.id.0)).unwrap().is_some());
                exchange_ops(&a, &b).await;
                assert!(a.replica.apply_pending().await.is_err(), "origin maintenance must still report the active vault fault");
                b.replica.apply_pending().await.unwrap();
                assert!(stored_secret(&b, &account.id).is_none(), "a vault failure must not suppress fleet withdrawal");
            } else {
                assert!(stored_secret(&a, &account.id).is_none(), "a withdrawal failure must not suppress vault deletion");
                assert!(fixture.seen.lock().iter().any(|(path, _)| path.ends_with("personal_access_tokens/self")), "a withdrawal failure must not suppress remote revocation");
            }
            let Node { dir, replica, sync, accounts, .. } = a;
            runtime_a.shutdown().await; drop(client); drop(service); drop(mesh_a); drop(runtime_a); drop(replica); drop(sync); drop(accounts);
            if vault_failure { std::fs::remove_dir(&secret_path).unwrap(); std::fs::rename(&backup, &secret_path).unwrap(); }
            let (a, restarted, mesh_a) = runtime_node(dir, "native-cleanup-a", &routes); connect_mesh(&mesh_a, &mesh_b);
            if !vault_failure {
                a.replica.transaction(|db, _, _| { db.execute_batch("DROP TRIGGER reject_native_withdrawal")?; Ok(()) }).await.unwrap();
            }
            a.sync.tick().await.unwrap(); exchange(&a, &b).await; b.sync.tick().await.unwrap();
            assert!(stored_secret(&a, &account.id).is_none() && stored_secret(&b, &account.id).is_none());
            assert!(restarted.forge_accounts().client_for_origin(&fixture.origin.id, &account.id).await.is_err());
            assert!(runtime_b.forge_accounts().client_for_origin(&fixture.origin.id, &account.id).await.is_err());
            let namespace = sync::seal::forge_account_id(&account.id.0);
            assert!(a.replica.transaction(move |db, membership, _| { Ok(sync::withdrawal(db, &membership.group, &namespace)?.is_some_and(|withdrawal| !withdrawal.retain_local)) }).await.unwrap());
            restarted.shutdown().await; runtime_b.shutdown().await;
            no_canaries(a.dir.path()); no_canaries(b.dir.path());
        }
        println!("FORGE_FLEET_CLEANUP_OK: real Runtime/FileStore and signed-journal failures; logout reports failure while revoking authorization and attempting independent cleanup; existing worker repairs durable revoked rows after restart; both peers lose credentials; cache access stays fenced; no plaintext canaries");
    }

    #[tokio::test]
    async fn real_runtime_forge_logout_failure_is_retried_by_idle_maintenance() {
        for vault_failure in [false, true] {
            let fixture = Fixture::start().await;
            let routes = Routes::default();
            let (a, runtime_a, mesh_a) = runtime_node(tempfile::tempdir().unwrap(), "idle-cleanup-a", &routes);
            let (b, runtime_b, mesh_b) = runtime_node(tempfile::tempdir().unwrap(), "idle-cleanup-b", &routes);
            connect_mesh(&mesh_a, &mesh_b); pair(&a, &b).await;
            runtime_a.register_forge_ca_policy(fixture.pem.as_bytes()).unwrap(); runtime_a.configure_forge_origin(&fixture.origin).unwrap();
            let service = runtime_a.forge_accounts();
            let account = service.connect_token(&fixture.origin.id, Zeroizing::new(ALICE.into()), ForgeCredentialScope::Fleet, &CancellationToken::new()).await.unwrap();
            exchange(&a, &b).await; b.sync.tick().await.unwrap();
            // Settle: nothing is due before the fault.
            a.sync.tick().await.unwrap();
            assert!(!a.sync.idle_due());
            let secret_path = a.dir.path().join("secrets.json"); let backup = a.dir.path().join("faulted-vault.json");
            if vault_failure {
                std::fs::rename(&secret_path, &backup).unwrap(); std::fs::create_dir(&secret_path).unwrap();
            } else {
                a.replica.transaction(|db, _, _| {
                    db.execute_batch(&format!("CREATE TRIGGER reject_native_withdrawal BEFORE INSERT ON replica_ops WHEN NEW.domain='{}' AND json_extract(NEW.payload_json,'$.kind')='withdraw' AND json_extract(NEW.payload_json,'$.account_id') LIKE 'forge:%' BEGIN SELECT RAISE(FAIL,'injected native withdrawal failure'); END;", Domain::Secrets.as_str()))?;
                    Ok(())
                }).await.unwrap();
            }
            assert!(service.logout(&account.id).await.is_err(), "unfinished cleanup must not report success");
            assert!(a.sync.idle_due(), "a failed logout cleanup arms the next idle tick");
            // Repair the fault without any change signal; only the idle tick runs.
            if vault_failure {
                std::fs::remove_dir(&secret_path).unwrap(); std::fs::rename(&backup, &secret_path).unwrap();
            } else {
                a.replica.transaction(|db, _, _| { db.execute_batch("DROP TRIGGER reject_native_withdrawal")?; Ok(()) }).await.unwrap();
            }
            a.replica.maintain(false).await;
            assert!(stored_secret(&a, &account.id).is_none(), "idle maintenance finishes vault cleanup");
            let namespace = sync::seal::forge_account_id(&account.id.0);
            assert!(a.replica.transaction(move |db, membership, _| { Ok(sync::withdrawal(db, &membership.group, &namespace)?.is_some_and(|withdrawal| !withdrawal.retain_local)) }).await.unwrap(),
                "idle maintenance finishes the fleet withdrawal");
            exchange(&a, &b).await; b.sync.tick().await.unwrap();
            assert!(stored_secret(&b, &account.id).is_none());
            drop(mesh_a); drop(mesh_b);
            runtime_a.shutdown().await; runtime_b.shutdown().await;
        }
    }

    /// The scans above rely on this: `Runtime::shutdown` waits for the native
    /// settings refresh that starts with the runtime, and a background refresh
    /// afterwards (a periodic tick or mesh receipt) writes nothing. Before,
    /// that first refresh prepared the managed profile after shutdown
    /// in CI.
    #[tokio::test]
    async fn runtime_shutdown_settles_native_profile_writes() {
        fn listing(path: &std::path::Path, out: &mut Vec<(std::path::PathBuf, u64, std::time::SystemTime)>) {
            for entry in std::fs::read_dir(path).unwrap().flatten() {
                let (file, metadata) = (entry.path(), entry.metadata().unwrap());
                if metadata.is_dir() { listing(&file, out); } else { out.push((file, metadata.len(), metadata.modified().unwrap())); }
            }
        }
        let routes = Routes::default();
        let (a, runtime_a, mesh_a) = runtime_node(tempfile::tempdir().unwrap(), "settled-shutdown-a", &routes);
        runtime_a.shutdown().await;
        let mut settled = Vec::new(); listing(a.dir.path(), &mut settled); settled.sort();
        runtime_a.refresh_native_settings_background().await.unwrap();
        // Room for a straggling blocking-pool write to land.
        tokio::time::sleep(Duration::from_millis(500)).await;
        let mut later = Vec::new(); listing(a.dir.path(), &mut later); later.sort();
        assert_eq!(later, settled, "the data directory changed after shutdown");
        drop(mesh_a);
    }

    #[tokio::test]
    async fn real_runtime_forge_fleet_publication_retains_validation_authority() {
        for (reconnect, change) in [(false, "origin"), (false, "trust"), (false, "cancel"), (true, "origin"), (true, "trust"), (true, "cancel"), (false, "activation"), (false, "secret")] {
            // Hang guard only; each case runs two real runtimes (#274).
            tokio::time::timeout(Duration::from_secs(300), async {
            println!("FORGE_FLEET_PUBLICATION_CASE: reconnect={reconnect}, change={change}");
            let fixture = Fixture::start().await;
            let routes = Routes::default();
            let (a, runtime_a, mesh_a) = runtime_node(tempfile::tempdir().unwrap(), "native-publication-a", &routes);
            let (b, runtime_b, mesh_b) = runtime_node(tempfile::tempdir().unwrap(), "native-publication-b", &routes);
            connect_mesh(&mesh_a, &mesh_b); pair(&a, &b).await;
            runtime_a.register_forge_ca_policy(fixture.pem.as_bytes()).unwrap(); runtime_a.configure_forge_origin(&fixture.origin).unwrap();
            let service = runtime_a.forge_accounts();
            let previous = if reconnect { Some(service.connect_token(&fixture.origin.id, Zeroizing::new(ALICE.into()), ForgeCredentialScope::Fleet, &CancellationToken::new()).await.unwrap()) } else { None };
            if reconnect { exchange(&a, &b).await; b.sync.tick().await.unwrap(); }
            // Hold the real journal writer, not a stand-in saved callback. The
            // turn guard keeps maintenance from owning the account while queued.
            let turn = a.sync.hold_maintenance_for_test().await;
            let replica = a.replica.clone();
            let (entered, reached) = tokio::sync::oneshot::channel();
            let (release, blocked) = std::sync::mpsc::channel();
            let barrier = tokio::spawn(async move {
                replica.transaction(move |_, _, _| {
                    entered.send(()).unwrap();
                    // Held until the test releases it (or drops the sender on
                    // failure). A deadline here let the writer go on its own on
                    // a loaded machine while the test still relied on it (#274).
                    blocked.recv().map_err(|_| ReplicaError::Invalid)?;
                    Ok(())
                }).await
            });
            tokio::time::timeout(Duration::from_secs(60), reached).await.unwrap().unwrap();
            let cancel = CancellationToken::new(); let caller = cancel.clone(); let connecting = service.clone();
            let origin_id = fixture.origin.id.clone(); let previous_id = previous.as_ref().map(|account| account.id.clone());
            let pending = tokio::spawn(async move {
                match previous_id {
                    Some(id) => connecting.reconnect_token(&id, Zeroizing::new(ALICE.into()), &caller).await,
                    None => connecting.connect_token(&origin_id, Zeroizing::new(ALICE.into()), ForgeCredentialScope::Fleet, &caller).await,
                }
            });
            let generation = previous.as_ref().map_or(1, |account| account.authorization_generation + 1);
            let installed = tokio::time::timeout(Duration::from_secs(60), async {
                loop {
                    if let Some(account) = service.sync_accounts().unwrap().into_iter().find(|account| account.authorization_generation == generation && account.state == ForgeAccountState::Ready) { break account; }
                    tokio::time::sleep(Duration::from_millis(2)).await;
                }
            }).await.unwrap();
            let mut preserved = None;
            if change == "origin" || change == "trust" {
                let mut changed = fixture.origin.clone(); changed.revision += 1;
                if change == "trust" { changed.ca_policy = None; } else { changed.graphql_base = Some(format!("{}/new/graphql", changed.web_base)); }
                runtime_a.configure_forge_origin(&changed).unwrap();
            } else {
                cancel.cancel();
                if change == "activation" {
                    let mut newer = installed.clone(); newer.authorization_generation += 1;
                    runtime_a.core().compare_exchange_forge_account(Some(&installed), &newer).unwrap();
                    preserved = Some((newer.authorization_generation, stored_secret(&a, &installed.id).unwrap().revision));
                } else if change == "secret" {
                    let mut newer = stored_secret(&a, &installed.id).unwrap(); newer.revision += 1;
                    FileStore::new(a.dir.path().join("secrets.json")).set(&format!("forge.account.{}", installed.id.0), &newer.encode().unwrap()).unwrap();
                    preserved = Some((installed.authorization_generation, newer.revision));
                }
            }
            release.send(()).unwrap(); barrier.await.unwrap().unwrap();
            assert!(pending.await.unwrap().is_err(), "an obsolete validation must not return a successful connection");
            let namespace = sync::seal::forge_account_id(&installed.id.0);
            let key = SecretStoreVault::new(Arc::new(FileStore::new(a.dir.path().join("secrets.json")))).machine_key().unwrap(); let original = fixture.origin.clone();
            let minimum_revision = if change == "secret" { preserved.map(|(_, revision)| revision) } else { None };
            let published = a.replica.transaction(move |db, membership, _| {
                let mut query = db.prepare("SELECT payload_json FROM replica_ops WHERE domain=?1 AND json_extract(payload_json,'$.kind')='envelope' AND json_extract(payload_json,'$.account_id')=?2")?;
                let mut count = 0;
                for raw in query.query_map(rusqlite::params![Domain::Secrets.as_str(), &namespace], |row| row.get::<_, String>(0))? {
                    let SecretOp::Envelope(envelope) = serde_json::from_str(&raw?)? else { unreachable!() };
                    let sync::seal::OpenedSecret::Forge { payload, .. } = sync::seal::unseal::<crate::forge_accounts::ForgeSyncPayload>(&membership.group, &membership.local_author, &key, &envelope).unwrap() else { panic!("wrong credential namespace"); };
                    assert_eq!(payload.origin, original, "publication must not substitute the post-validation origin or CA");
                    if let Some(minimum) = minimum_revision { assert!(payload.secret.revision >= minimum, "a superseded credential must not enter the outgoing journal"); }
                    count += 1;
                }
                Ok(count)
            }).await.unwrap();
            if reconnect { assert!(published > 0, "the journal query must traverse the prior connection's encrypted grant"); }
            if let Some((generation, revision)) = preserved {
                assert_eq!(published, 0, "the obsolete activation must not mint an envelope");
                let current = service.sync_account(&installed.id).unwrap().unwrap();
                assert_eq!(current.state, ForgeAccountState::Ready); assert_eq!(current.authorization_generation, generation);
                assert_eq!(stored_secret(&a, &installed.id).unwrap().revision, revision);
                exchange_ops(&a, &b).await; b.replica.apply_pending().await.unwrap();
                assert!(stored_secret(&b, &installed.id).is_none(), "the recipient must not receive the superseded credential");
                drop(turn); a.sync.tick().await.unwrap(); exchange(&a, &b).await; b.sync.tick().await.unwrap();
                assert_eq!(stored_secret(&b, &installed.id).unwrap().revision, revision, "the existing worker publishes only the surviving revision");
            } else {
                assert_eq!(service.sync_account(&installed.id).unwrap().unwrap().state, ForgeAccountState::Revoked);
                assert!(stored_secret(&a, &installed.id).is_none());
                drop(turn); a.sync.tick().await.unwrap(); exchange(&a, &b).await; b.sync.tick().await.unwrap();
                assert!(stored_secret(&b, &installed.id).is_none());
                assert!(service.client_for_origin(&fixture.origin.id, &installed.id).await.is_err());
            }
            runtime_a.shutdown().await; runtime_b.shutdown().await;
            no_canaries(a.dir.path()); no_canaries(b.dir.path());
            }).await.expect("publication race must settle without waiting on its own maintenance guard");
        }
        println!("FORGE_FLEET_PUBLICATION_FENCE_OK: actual Runtime/native TLS/FileStore and held signed-journal publication; add and reconnect reject origin, CA and cancellation races; encrypted grants retain the validated snapshot; own installations are withdrawn, newer activation and credential revisions survive; no plaintext canaries");
    }
}

#[tokio::test]
async fn fleet_install_preserves_actual_scopes_without_admitting_non_inference_grants() {
    use noli_gateway::auth::{GrantedScopes, OAuthTokenSet};
    let mock = MockNative::start().await;
    let [a, b, _c] = fleet(&mock).await;
    for scopes in [GrantedScopes::Unknown, GrantedScopes::Known(Default::default()),
        GrantedScopes::Known(["user:profile".into()].into_iter().collect()),
        GrantedScopes::Known(["user:inference".into()].into_iter().collect())] {
        let allowed = scopes.contains("user:inference") != Some(false);
        let tokens = OAuthTokenSet { access: "fleet-scope-access".to_owned().into(),
            refresh: Some("fleet-scope-refresh".to_owned().into()), expires_ms: now_ms() + 3_600_000,
            scopes: scopes.clone(), id_token: None,
            extra: std::collections::BTreeMap::from([("device_id".into(), "d".repeat(64))]) };
        let record = a.accounts.save(ProviderFamily::Anthropic, Channel::Subscription, "Fleet scope".into(),
            SecretSyncScope::Fleet, SecretMaterial::OAuth(tokens), None).await.unwrap();
        exchange(&a, &b).await;
        b.sync.tick().await.unwrap();
        let installed = b.accounts.accounts.get(&record.id).unwrap();
        let expected_state = if allowed { AccountState::Ready } else {
            AccountState::Error { code: "oauth_inference_scope_missing".into() }
        };
        assert_eq!(record.state, expected_state);
        assert_eq!(installed.state, expected_state);
        assert!(matches!(b.accounts.vault.get(&installed.secret).await.unwrap().unwrap(),
            SecretMaterial::OAuth(tokens) if tokens.scopes == scopes && tokens.refresh.as_deref().map(String::as_str) == Some("fleet-scope-refresh")));
        let grant = b.accounts.access.access(&record.id).await;
        if allowed { assert_eq!(grant.unwrap().scopes, scopes); }
        else { assert!(matches!(grant, Err(noli_gateway::auth::AuthError::NeedsSignIn(_)))); }
    }
    assert_eq!(mock.stats().refresh_calls, 0);
}

/// Synthetic native credentials exercise mesh ownership, not official refresh behavior.
async fn native_login(node: &Node, mock: &MockNative, family: ProviderFamily, expires_in_ms: i64) -> AccountRecord {
    let mut tokens = client(mock).login(family, &AccountId::generate(), Default::default(), Arc::new(|_| {}), &CancellationToken::new()).await.unwrap();
    tokens.expires_ms = now_ms() + expires_in_ms;
    let record = node.accounts.save(family, Channel::Subscription, "Native fleet".into(),
        SecretSyncScope::Fleet, SecretMaterial::OAuth(tokens), None).await.unwrap();
    node.sync.tick().await.unwrap();
    record
}

/// `credential_refresh` v1, holder side: an ordinary request renews nothing
/// outside the native 300 s window; a reported rejection forces one refresh
/// only while the holder's signed head is still the generation the follower
/// saw; the follower then pulls the rotation through ordinary sync.
#[tokio::test]
async fn credential_refresh_holder_renews_only_for_the_followers_current_generation() {
    let mock = MockNative::start().await;
    let [a, b, _c] = fleet(&mock).await;
    let record = native_login(&a, &mock, ProviderFamily::OpenAi, 8 * 3_600_000).await;
    exchange(&a, &b).await;
    assert!(a.sync.may_refresh(&record.id));
    assert!(!b.sync.may_refresh(&record.id));
    let observed = serde_json::to_value(b.replica.telemetry_context(record.id.clone()).await.unwrap().generation).unwrap();
    assert!(!observed.is_null(), "the follower holds the signed head");
    let ask = |version: u32, rejected: bool| GatewaySyncPayload(serde_json::json!({
        "credential_refresh": version, "account_id": record.id.as_str(), "generation": observed.clone(), "rejected": rejected,
    }));
    let pull = |reply: GatewaySyncPayload| {
        assert_eq!(reply.0["credential_refresh"], 1);
        reply.0["pull"].as_bool().unwrap()
    };
    assert!(pull(a.replica.exchange("b".into(), ask(1, false)).await.unwrap()));
    assert_eq!(mock.stats().refreshes, 0, "outside the window an ordinary request renews nothing");
    assert!(pull(a.replica.exchange("b".into(), ask(1, true)).await.unwrap()));
    assert_eq!(mock.stats().refreshes, 1, "a rejection of the current generation forces one refresh");
    assert!(pull(a.replica.exchange("b".into(), ask(1, true)).await.unwrap()), "a superseded generation is told to pull");
    assert_eq!(mock.stats().refreshes, 1, "a peer cannot force a second rotation of fresh tokens");
    exchange(&a, &b).await;
    assert_eq!(b.head(&record.id).await, a.head(&record.id).await, "the follower pulled the rotation");
    // Unknown request versions are refused, as an older peer refuses v1.
    assert!(a.replica.exchange("b".into(), ask(2, true)).await.is_err());
    assert_eq!(mock.stats().refreshes, 1);
}

/// Follower side without a reachable holder (an older or offline peer): the
/// near-expiry token is still used, and the follower never refreshes itself.
#[tokio::test]
async fn native_follower_without_a_reachable_holder_keeps_its_valid_token() {
    for family in [ProviderFamily::Anthropic, ProviderFamily::OpenAi] {
    let mock = MockNative::start().await;
    let [a, b, _c] = fleet(&mock).await;
    let record = native_login(&a, &mock, family, 200_000).await;
    exchange(&a, &b).await;
    b.sync.tick().await.unwrap();
    assert!(!b.sync.may_refresh(&record.id));
    let grant = b.accounts.access.access(&record.id).await.unwrap();
    let Some(SecretMaterial::OAuth(installed)) = b.accounts.vault.get(&record.secret).await.unwrap() else {
        panic!("installed OAuth material");
    };
    assert!(matches!(&grant.header, noli_gateway::auth::AuthHeader::Bearer(token) if *token == installed.access));
    assert_eq!(mock.stats().refreshes, 0, "a follower never posts the token endpoint");
    }
}

#[tokio::test]
async fn native_near_expiry_owner_rotates_once_and_followers_adopt_the_durable_generation() {
    for family in [ProviderFamily::Anthropic, ProviderFamily::OpenAi] {
        let mock = MockNative::start().await;
        let [a, b, _c] = fleet(&mock).await;
        let record = native_login(&a, &mock, family, 200_000).await;
        exchange(&a, &b).await;
        assert!(a.sync.may_refresh(&record.id));
        assert!(!b.sync.may_refresh(&record.id));
        let follower = b.accounts.access.access(&record.id).await.unwrap();
        assert_eq!(mock.stats().refreshes, 0, "a valid follower credential cannot rotate");
        let owner = a.accounts.access.access(&record.id).await.unwrap();
        assert_eq!(mock.stats().refreshes, 1);
        assert!(matches!((&follower.header, &owner.header), (noli_gateway::auth::AuthHeader::Bearer(left), noli_gateway::auth::AuthHeader::Bearer(right)) if left != right));
        exchange(&a, &b).await;
        let installed = b.accounts.access.access(&record.id).await.unwrap();
        assert!(matches!((&installed.header, &owner.header), (noli_gateway::auth::AuthHeader::Bearer(left), noli_gateway::auth::AuthHeader::Bearer(right)) if left == right));
        assert_eq!(b.head(&record.id).await, a.head(&record.id).await);
        assert_eq!(mock.stats().refreshes, 1, "adopting native rotation never dispatches another refresh");
        assert_eq!(mock.stats().reuse_detections, 0);
    }
}

#[tokio::test]
async fn adversarial_last_recipient_revocation_deletes_credentials_but_preserves_account_settings() {
    let mock = MockNative::start().await;
    let [a, b] = pair(&mock).await;
    let record = login(&a, &mock).await;
    exchange(&a, &b).await;
    assert!(b.accounts.access.access(&record.id).await.is_ok());
    b.accounts.update(&record.id, noli_gateway::auth::lifecycle::AccountUpdate {
        order: Some(7), ..Default::default()
    }).await.unwrap();
    b.replica.set_grants("a".into(), vec![noli_ui_api::gateway::GatewayDomain::Secrets], false).await.unwrap();
    b.sync.tick().await.unwrap();
    assert!(b.accounts.access.access(&record.id).await.is_err());
    assert!(b.accounts.vault.get(&record.secret).await.unwrap().is_none());
    let retained = b.accounts.accounts.get(&record.id).expect("lost sharing must not erase the reconnectable account or its settings");
    assert_eq!(retained.origin, record.origin);
    assert_ne!(retained.state, AccountState::Ready);
    assert_eq!(b.accounts.settings.rule(&record.id).unwrap().order, 7);
}

#[cfg(unix)]
mod admission_streams {
    use super::*;
    use async_trait::async_trait;
    use futures::{FutureExt, StreamExt};
    use noli_gateway::auth::refresh::CredentialObserver;
    use noli_gateway::canonical::WireProtocol;
    use noli_gateway::provider::{AccountCtx, AttemptCtx, AttemptTimeouts, PassthroughRewrite, ProviderAdapter, ProviderError,
        UpstreamBody, UpstreamOperation, UpstreamResponse, native_cli::{NativeAdapter, NativeClientHost, NativeRuntime,
        NativeRuntimeResolver, RequestContext, RequestPurpose}, openai::OpenAiAdapter};
    use std::path::PathBuf;
    use tokio::{io::{AsyncReadExt, AsyncWriteExt}, net::{TcpListener, TcpStream}};

    struct Runtime(PathBuf);
    #[async_trait]
    impl NativeRuntimeResolver for Runtime {
        async fn resolve(&self, _: ProviderFamily, cancel: &CancellationToken) -> std::result::Result<NativeRuntime, ProviderError> {
            if cancel.is_cancelled() { return Err(ProviderError::Cancelled); }
            Ok(NativeRuntime { runtime: self.0.clone(), executable: self.0.clone(), sdk_module: None, retention: None })
        }
        async fn verify(&self, _: ProviderFamily, pinned: &NativeRuntime, cancel: &CancellationToken) -> std::result::Result<(), ProviderError> {
            if cancel.is_cancelled() { return Err(ProviderError::Cancelled); }
            if pinned.runtime != self.0 || pinned.executable != self.0 || pinned.sdk_module.is_some() {
                return Err(ProviderError::Unsupported("synthetic mesh runtime".into()));
            }
            Ok(())
        }
    }

    struct AdmissionProbe {
        sync: Weak<SecretSync>,
        observations: parking_lot::Mutex<Vec<(AccountId, bool)>>,
    }
    impl AdmissionProbe {
        fn attach(node: &Node) -> Arc<Self> {
            let probe = Arc::new(Self { sync: Arc::downgrade(&node.sync), observations: Default::default() });
            let observer: Arc<dyn CredentialObserver> = probe.clone();
            node.accounts.access.observe_credentials(Arc::downgrade(&observer));
            probe
        }
    }
    impl CredentialObserver for AdmissionProbe {
        fn replaced(&self, _: &AccountId, _: Option<&SecretMaterial>) {}
        fn removed(&self, id: &AccountId) {
            // A lifecycle observer may synchronously read admission. Cancellation
            // must publish denial first, without holding the admission state lock.
            let allowed = self.sync.upgrade().unwrap().may_access(id);
            self.observations.lock().push((id.clone(), allowed));
        }
    }

    // The real host/adapter owns a synthetic JSONL process and a descendant.
    // Their inherited TCP socket closes only when the owned process tree stops.
    struct Fixture {
        _host: Arc<NativeClientHost>,
        adapter: NativeAdapter,
        gate: TcpListener,
    }
    struct StreamSockets {
        owned: TcpStream,
        release: TcpStream,
    }
    impl Fixture {
        async fn new(node: &Node) -> Self {
            use std::os::unix::fs::PermissionsExt;
            let runtime_node = std::env::var_os("NOLI_NATIVE_TEST_NODE").map(PathBuf::from).or_else(||
                std::env::var_os("PATH").and_then(|path| std::env::split_paths(&path)
                    .map(|entry| entry.join("node")).find(|path| path.is_file())))
                .expect("native mesh stream tests require Node or NOLI_NATIVE_TEST_NODE");
            let runtime_node = std::fs::canonicalize(runtime_node).unwrap();
            let gate = TcpListener::bind("127.0.0.1:0").await.unwrap();
            let script = node.dir.path().join("mesh-stream.mjs");
            std::fs::write(&script, r#"
import readline from 'node:readline';
import net from 'node:net';
import {spawn} from 'node:child_process';
const pending=new Map();
const emit=value=>process.stdout.write(JSON.stringify(value)+'\n');
readline.createInterface({input:process.stdin}).on('line',async line=>{
 const {id,method,params}=JSON.parse(line);
 if(method==='ackDispatch'){pending.get(id)?.();pending.delete(id);return;}
 if(method!=='infer'){emit({id,result:null});return;}
 const ack=new Promise(resolve=>pending.set(id,resolve));
 emit({id,event:{type:'input_status',status:'dispatched'}});await ack;
 const response={id:'mesh-'+params.id,model:params.model,status:'in_progress',output:[],usage:null};
 const sse=data=>emit({id,event:{type:'sse',data:'event: '+data.type+'\ndata: '+JSON.stringify(data)+'\n\n'}});
 sse({type:'response.created',response});
 const owned=net.connect(PORT,'127.0.0.1');
 await new Promise(resolve=>owned.once('connect',resolve));
 const child=spawn(process.execPath,['-e','setInterval(()=>{},100000)'],{stdio:['ignore','ignore','ignore',owned]});
 await new Promise(resolve=>child.once('spawn',resolve));
 owned.write('owned');
 // The descendant inherits only the EOF proof, never the release reader.
 const release=net.connect(PORT,'127.0.0.1');
 await new Promise(resolve=>release.once('connect',resolve));
 const released=new Promise(resolve=>release.once('data',resolve));
 release.write('drain');await released;
 child.kill();owned.end();release.write('finished');release.end();
 sse({type:'response.completed',response:{...response,status:'completed',usage:{input_tokens:1,output_tokens:1}}});
 emit({id,event:{type:'complete'}});emit({id,result:null});
});
"#.replace("PORT", &gate.local_addr().unwrap().port().to_string())).unwrap();
            fn quote(path: &std::path::Path) -> String { format!("'{}'", path.to_str().unwrap().replace('\'', "'\\''")) }
            let runtime = node.dir.path().join("mesh-runtime");
            std::fs::write(&runtime, format!("#!/bin/sh\nexec {} {}\n", quote(&runtime_node), quote(&script))).unwrap();
            std::fs::set_permissions(&runtime, std::fs::Permissions::from_mode(0o700)).unwrap();
            let host = Arc::new(NativeClientHost::new(node.dir.path().join("native-profiles"), Arc::new(Runtime(runtime)), node.accounts.vault.clone()));
            let observer: Arc<dyn CredentialObserver> = host.clone();
            node.accounts.access.observe_credentials(Arc::downgrade(&observer));
            let adapter = NativeAdapter::new(Arc::new(OpenAiAdapter::new().unwrap()), host.clone());
            Self { _host: host, adapter, gate }
        }
        async fn stream(&self, node: &Node, record: &AccountRecord) -> (UpstreamResponse, StreamSockets) {
            let access = node.accounts.access.access(&record.id).await.unwrap();
            let account = AccountCtx { record: record.clone(), access: access.clone(), proxy: None, headers: Default::default() };
            let ctx = AttemptCtx {
                request: noli_gateway::ids::RequestId::generate(), attempt: noli_gateway::ids::AttemptId::generate(),
                operation: UpstreamOperation::Generate, account, access, upstream_model: "mesh-model".into(), proxy: None,
                extra_headers: Default::default(), timeouts: AttemptTimeouts {
                    first_event: tokio::time::Instant::now() + Duration::from_secs(30), total: None,
                }, progress: Default::default(), stream: true, native_tools: Default::default(), client_frames: None,
                session: None, caller: None, native: Some(RequestContext { omit_omp_session_metadata: false, session: "mesh-session".into(), purpose: RequestPurpose::Main, omit_omp_cache_key: false, }), input_accepted: Arc::new(std::sync::atomic::AtomicBool::new(false)),
            };
            let accepted = ctx.input_accepted.clone();
            let response = self.adapter.send(ctx, UpstreamBody::Passthrough {
                protocol: WireProtocol::OpenAiResponses, rewrite: PassthroughRewrite::default(),
                bytes: serde_json::to_vec(&serde_json::json!({"model":"mesh-model","input":[],"stream":true})).unwrap().into(),
            }, CancellationToken::new()).await.unwrap();
            let (mut owned, _) = tokio::time::timeout(Duration::from_secs(5), self.gate.accept()).await.unwrap().unwrap();
            let mut ready = [0; 5];
            owned.read_exact(&mut ready).await.unwrap();
            assert_eq!(&ready, b"owned");
            let (mut release, _) = tokio::time::timeout(Duration::from_secs(5), self.gate.accept()).await.unwrap().unwrap();
            release.read_exact(&mut ready).await.unwrap();
            assert_eq!(&ready, b"drain");
            assert!(accepted.load(std::sync::atomic::Ordering::Acquire));
            (response, StreamSockets { owned, release })
        }
    }

    async fn assert_still_draining(response: &mut UpstreamResponse) {
        assert!(!response.body.next().await.unwrap().unwrap().raw.is_empty());
        assert!(response.body.next().now_or_never().is_none(), "accepted stream terminated before its synthetic provider was released");
    }

    async fn assert_revoked(response: &mut UpstreamResponse, socket: &mut StreamSockets) {
        assert_eq!(tokio::time::timeout(Duration::from_secs(5), socket.owned.read(&mut [0])).await
            .expect("mesh admission loss left an owned native process tree alive while cleanup was blocked").unwrap(), 0);
        tokio::time::timeout(Duration::from_secs(5), async {
            let mut failed = false;
            while let Some(chunk) = response.body.next().await { failed |= chunk.is_err(); }
            assert!(failed, "revoked downstream stream must fail, not complete successfully");
        }).await.expect("mesh revocation left the downstream stream open");
    }

    async fn finish_authorized(response: &mut UpstreamResponse, socket: &mut StreamSockets) {
        socket.release.write_all(b"finish").await.unwrap();
        let mut acknowledged = [0; 8];
        tokio::time::timeout(Duration::from_secs(5), socket.release.read_exact(&mut acknowledged)).await
            .expect("synthetic provider did not receive its release signal").unwrap();
        assert_eq!(&acknowledged, b"finished");
        let mut frames = Vec::new();
        let drained = tokio::time::timeout(Duration::from_secs(5), async {
            while let Some(chunk) = response.body.next().await {
                let chunk = chunk.expect("membership revision or ordinary rotation truncated authorized output");
                frames.push(String::from_utf8_lossy(&chunk.raw).into_owned());
            }
        }).await;
        assert!(drained.is_ok(), "authorized stream did not terminate after synthetic completion; frames: {frames:?}");
        assert!(frames.iter().any(|frame| frame.contains("response.completed")), "authorized stream lost completion: {frames:?}");
    }

    #[tokio::test]
    async fn mesh_admission_loss_stops_current_and_retired_native_streams_before_locked_cleanup() {
        let mock = MockNative::start().await;
        let [a, b] = pair(&mock).await;
        let record = native_login(&a, &mock, ProviderFamily::OpenAi, 8 * 3_600_000).await;
        exchange(&a, &b).await;
        let probe = AdmissionProbe::attach(&b);
        let fixture = Fixture::new(&b).await;
        let (mut retired, mut retired_socket) = fixture.stream(&b, &record).await;
        a.accounts.access.force_refresh(&record.id).await.unwrap();
        exchange(&a, &b).await;
        let (mut current, mut current_socket) = fixture.stream(&b, &record).await;
        assert_still_draining(&mut retired).await;
        assert_still_draining(&mut current).await;
        let cleanup_lock = b.accounts.access.lock_account(&record.id).await;
        b.replica.settings.revoke("a").await.unwrap();
        b.sync.observe_leases().await.unwrap();
        assert!(!b.sync.may_access(&record.id));
        let published = b.sync.admission_publication_for_test();
        let cleanup = tokio::spawn({ let sync = b.sync.clone(); async move { sync.tick().await } });
        tokio::time::timeout(Duration::from_secs(5), published).await.unwrap().unwrap();
        assert!(!cleanup.is_finished(), "the account lock must actually block cleanup");
        assert!(b.accounts.vault.get(&record.secret).await.unwrap().is_some());
        assert!(b.ready(&record.id), "cleanup has not yet changed the account row");
        assert_revoked(&mut retired, &mut retired_socket).await;
        assert_revoked(&mut current, &mut current_socket).await;
        assert_eq!(*probe.observations.lock(), vec![(record.id.clone(), false)]);
        b.sync.observe_leases().await.unwrap();
        assert_eq!(probe.observations.lock().len(), 1, "unchanged denial must not repeat hard cancellation");
        drop(cleanup_lock);
        tokio::time::timeout(Duration::from_secs(5), cleanup).await.unwrap().unwrap().unwrap();
        assert_reconnect_required(&b, &record).await;
    }

    #[tokio::test]
    async fn mesh_membership_change_keeps_authorized_current_and_retired_native_streams() {
        for local_author in [false, true] {
            let mock = MockNative::start().await;
            let [a, b, _c] = fleet(&mock).await;
            let record = native_login(&a, &mock, ProviderFamily::OpenAi, 8 * 3_600_000).await;
            exchange(&a, &b).await;
            let node = if local_author { &a } else { &b };
            let fixture = Fixture::new(node).await;
            let (mut retired, mut retired_socket) = fixture.stream(node, &record).await;
            a.accounts.access.force_refresh(&record.id).await.unwrap();
            exchange(&a, &b).await;
            let (mut current, mut current_socket) = fixture.stream(node, &record).await;
            if local_author { node.replica.settings.revoke("c").await.unwrap(); }
            node.replica.settings.revoke(if local_author { "b" } else { "a" }).await.unwrap();
            node.sync.observe_leases().await.unwrap();
            node.sync.observe_leases().await.unwrap();
            assert!(node.sync.may_access(&record.id), "the local author or surviving recipient retains authority");
            for response in [&mut retired, &mut current] { assert_still_draining(response).await; }
            finish_authorized(&mut retired, &mut retired_socket).await;
            finish_authorized(&mut current, &mut current_socket).await;
        }
    }

    #[tokio::test]
    async fn stale_denial_snapshot_cannot_cancel_reauthorized_native_stream() {
        let mock = MockNative::start().await;
        let [a, b, _c] = fleet(&mock).await;
        let record = native_login(&a, &mock, ProviderFamily::OpenAi, 8 * 3_600_000).await;
        exchange(&a, &b).await;
        let probe = AdmissionProbe::attach(&b);
        let fixture = Fixture::new(&b).await;
        b.replica.settings.revoke("a").await.unwrap();
        b.replica.settings.revoke("c").await.unwrap();
        let (snapshotted, resume) = b.sync.pause_after_key_publication_for_test();
        let maintenance = tokio::spawn({ let sync = b.sync.clone(); async move { sync.tick().await } });
        tokio::time::timeout(Duration::from_secs(5), snapshotted).await.unwrap().unwrap();
        b.authorize(&a).await;
        b.sync.observe_leases().await.unwrap();
        assert!(b.sync.may_access(&record.id), "the newer snapshot restores recipient continuity");
        let (mut response, mut socket) = fixture.stream(&b, &record).await;
        let cleanup_lock = b.accounts.access.lock_account(&record.id).await;
        let published = b.sync.admission_publication_for_test();
        resume.send(()).unwrap();
        tokio::time::timeout(Duration::from_secs(5), published).await.unwrap().unwrap();
        assert!(b.sync.may_access(&record.id));
        assert!(probe.observations.lock().is_empty(), "the old denial must not hard-stop newer authorized work");
        assert_still_draining(&mut response).await;
        finish_authorized(&mut response, &mut socket).await;
        drop(cleanup_lock);
        tokio::time::timeout(Duration::from_secs(5), maintenance).await.unwrap().unwrap().unwrap();
    }

    #[tokio::test]
    async fn origin_withdrawal_stops_current_and_retired_native_streams_before_locked_or_failed_cleanup() {
        for failed_cleanup in [false, true] {
            let mock = MockNative::start().await;
            let [a, b] = pair(&mock).await;
            let record = native_login(&a, &mock, ProviderFamily::OpenAi, 8 * 3_600_000).await;
            exchange(&a, &b).await;
            let probe = AdmissionProbe::attach(&a);
            let fixture = Fixture::new(&a).await;
            let (mut retired, mut retired_socket) = fixture.stream(&a, &record).await;
            a.accounts.access.force_refresh(&record.id).await.unwrap();
            exchange(&a, &b).await;
            let (mut current, mut current_socket) = fixture.stream(&a, &record).await;
            assert_still_draining(&mut retired).await;
            assert_still_draining(&mut current).await;
            let cleanup_lock = a.accounts.access.lock_account(&record.id).await;
            b.accounts.remove(&record.id, true).await.unwrap();
            tokio::time::timeout(Duration::from_secs(5), receive_only(&a, &b)).await
                .expect("withdrawal receipt must not await an account lock or a reentrant admission observer");
            assert!(!a.sync.may_access(&record.id));
            assert!(a.accounts.vault.get(&record.secret).await.unwrap().is_some());
            assert!(a.ready(&record.id), "receipt must precede vault and row cleanup");
            if failed_cleanup {
                a.vault_delete_failure.store(true, std::sync::atomic::Ordering::Release);
                drop(cleanup_lock);
                a.sync.tick().await.unwrap();
                assert!(a.accounts.vault.get(&record.secret).await.unwrap().is_some(), "vault deletion must really fail");
                assert!(a.ready(&record.id));
                assert_revoked(&mut retired, &mut retired_socket).await;
                assert_revoked(&mut current, &mut current_socket).await;
                a.vault_delete_failure.store(false, std::sync::atomic::Ordering::Release);
            } else {
                let published = a.sync.admission_publication_for_test();
                let cleanup = tokio::spawn({ let sync = a.sync.clone(); async move { sync.tick().await } });
                tokio::time::timeout(Duration::from_secs(5), published).await.unwrap().unwrap();
                assert!(!cleanup.is_finished(), "cleanup must actually wait for the account lock");
                assert_revoked(&mut retired, &mut retired_socket).await;
                assert_revoked(&mut current, &mut current_socket).await;
                assert_eq!(*probe.observations.lock(), vec![(record.id.clone(), false)]);
                receive_only(&a, &b).await;
                a.sync.observe_leases().await.unwrap();
                assert_eq!(probe.observations.lock().len(), 1, "repeated receipt must not hard-stop twice");
                drop(cleanup_lock);
                tokio::time::timeout(Duration::from_secs(5), cleanup).await.unwrap().unwrap().unwrap();
            }
            a.sync.tick().await.unwrap();
            assert_removed(&a, &record).await;
        }
    }

    #[tokio::test]
    async fn local_withdrawal_stops_current_and_retired_native_streams_before_failed_cleanup() {
        let mock = MockNative::start().await;
        let [a, b] = pair(&mock).await;
        let record = native_login(&a, &mock, ProviderFamily::OpenAi, 8 * 3_600_000).await;
        exchange(&a, &b).await;
        let probe = AdmissionProbe::attach(&a);
        let fixture = Fixture::new(&a).await;
        let (mut retired, mut retired_socket) = fixture.stream(&a, &record).await;
        a.accounts.access.force_refresh(&record.id).await.unwrap();
        exchange(&a, &b).await;
        let (mut current, mut current_socket) = fixture.stream(&a, &record).await;
        assert_still_draining(&mut retired).await;
        assert_still_draining(&mut current).await;
        a.vault_delete_failure.store(true, std::sync::atomic::Ordering::Release);
        assert!(tokio::time::timeout(Duration::from_secs(5), a.accounts.remove(&record.id, true)).await.unwrap().is_err());
        assert!(!a.sync.may_access(&record.id));
        assert!(a.accounts.vault.get(&record.secret).await.unwrap().is_some());
        assert!(a.ready(&record.id));
        assert_revoked(&mut retired, &mut retired_socket).await;
        assert_revoked(&mut current, &mut current_socket).await;
        assert_eq!(*probe.observations.lock(), vec![(record.id.clone(), false)]);
        a.sync.observe_leases().await.unwrap();
        assert_eq!(probe.observations.lock().len(), 1);
        a.vault_delete_failure.store(false, std::sync::atomic::Ordering::Release);
        a.sync.tick().await.unwrap();
        assert_removed(&a, &record).await;
    }

    #[tokio::test]
    async fn retaining_author_and_reauthorized_native_streams_survive_repeated_and_stale_withdrawals() {
        for retaining_origin in [true, false] {
            retaining_author_stream_continuity(retaining_origin).await;
        }
    }

    async fn retaining_author_stream_continuity(retaining_origin: bool) {
        let mock = MockNative::start().await;
        let [origin, recipient] = pair(&mock).await;
        let record = native_login(&origin, &mock, ProviderFamily::OpenAi, 8 * 3_600_000).await;
        exchange(&origin, &recipient).await;
        let (a, b) = if retaining_origin { (&origin, &recipient) } else { (&recipient, &origin) };
        let probe = AdmissionProbe::attach(&a);
        let fixture = Fixture::new(&a).await;
        let (mut retired, mut retired_socket) = fixture.stream(&a, &record).await;
        origin.accounts.access.force_refresh(&record.id).await.unwrap();
        exchange(&origin, &recipient).await;
        let (mut retained, mut retained_socket) = fixture.stream(&a, &record).await;
        a.accounts.update(&record.id, noli_gateway::auth::lifecycle::AccountUpdate {
            sync: Some(SecretSyncScope::ThisMachine), ..Default::default()
        }).await.unwrap();
        receive_only(&b, &a).await;
        receive_only(&a, &b).await;
        a.sync.observe_leases().await.unwrap();
        assert!(a.sync.may_access(&record.id));
        assert!(probe.observations.lock().is_empty(), "retaining author must never lose local inference authority");
        assert_still_draining(&mut retired).await;
        assert_still_draining(&mut retained).await;
        // An old maintenance continuation contains the withdrawal. Reauthorize
        // and dispatch a new generation before that continuation can publish it.
        let (snapshotted, resume) = a.sync.pause_after_key_publication_for_test();
        let maintenance = tokio::spawn({ let sync = a.sync.clone(); async move { sync.tick().await } });
        tokio::time::timeout(Duration::from_secs(5), snapshotted).await.unwrap().unwrap();
        a.accounts.update(&record.id, noli_gateway::auth::lifecycle::AccountUpdate {
            sync: Some(SecretSyncScope::Fleet), ..Default::default()
        }).await.unwrap();
        // A recipient retaining the account must observe its new shared head:
        // its old admission snapshot intentionally contains no shared account.
        // Re-sharing grants this author the replacement lease; do not request
        // renewal until that authenticated authority is visible locally.
        a.sync.observe_leases().await.unwrap();
        assert!(a.sync.may_refresh(&record.id), "the re-sharing author must hold its replacement lease");
        // Scope changes do not rotate native credential generations. Create a
        // distinct current worker rather than queue behind the retained call.
        a.accounts.access.force_refresh(&record.id).await.unwrap();
        let (mut current, mut current_socket) = fixture.stream(&a, &record).await;
        let published = a.sync.admission_publication_for_test();
        resume.send(()).unwrap();
        tokio::time::timeout(Duration::from_secs(5), published).await.unwrap().unwrap();
        tokio::time::timeout(Duration::from_secs(5), maintenance).await.unwrap().unwrap().unwrap();
        receive_only(&a, &b).await;
        a.sync.observe_leases().await.unwrap();
        assert!(a.sync.may_access(&record.id));
        assert!(probe.observations.lock().is_empty(), "stale withdrawal must not cancel newly acquired authority");
        assert_still_draining(&mut current).await;
        finish_authorized(&mut retired, &mut retired_socket).await;
        finish_authorized(&mut retained, &mut retained_socket).await;
        finish_authorized(&mut current, &mut current_socket).await;
    }

    #[tokio::test]
    async fn older_withdrawal_snapshot_cannot_cancel_newly_published_native_generation() {
        let mock = MockNative::start().await;
        let [a, b] = pair(&mock).await;
        let record = native_login(&a, &mock, ProviderFamily::OpenAi, 8 * 3_600_000).await;
        exchange(&a, &b).await;
        let probe = AdmissionProbe::attach(&a);
        let fixture = Fixture::new(&a).await;
        let (mut retired, mut retired_socket) = fixture.stream(&a, &record).await;
        b.accounts.update(&record.id, noli_gateway::auth::lifecycle::AccountUpdate {
            sync: Some(SecretSyncScope::ThisMachine), ..Default::default()
        }).await.unwrap();
        // Stop exactly after the authenticated withdrawal's writer reread, not
        // before it: another publication must outrank this suspended snapshot.
        let (snapshotted, resume) = a.sync.pause_after_withdrawal_snapshot_for_test();
        let delayed = tokio::spawn({ let sync = a.sync.clone(); let replica = a.replica.clone(); let peer = b.accounts.origin.to_string();
            let envelope = b.replica.outgoing(a.accounts.origin.to_string()).await.unwrap();
            async move {
                replica.receive(peer, envelope).await.unwrap();
                sync.observe_leases().await.unwrap();
            }
        });
        tokio::time::timeout(Duration::from_secs(5), snapshotted).await.unwrap().unwrap();
        b.accounts.update(&record.id, noli_gateway::auth::lifecycle::AccountUpdate {
            sync: Some(SecretSyncScope::Fleet), ..Default::default()
        }).await.unwrap();
        b.accounts.access.force_refresh(&record.id).await.unwrap();
        receive_only(&a, &b).await;
        a.sync.tick().await.unwrap();
        assert!(a.sync.may_access(&record.id));
        let (mut current, mut current_socket) = fixture.stream(&a, &record).await;
        resume.send(()).unwrap();
        tokio::time::timeout(Duration::from_secs(5), delayed).await.unwrap().unwrap();
        receive_only(&a, &b).await;
        a.sync.observe_leases().await.unwrap();
        assert!(a.sync.may_access(&record.id));
        assert!(probe.observations.lock().is_empty(), "older withdrawal snapshot canceled newer authorized native work");
        assert_still_draining(&mut retired).await;
        assert_still_draining(&mut current).await;
        finish_authorized(&mut retired, &mut retired_socket).await;
        finish_authorized(&mut current, &mut current_socket).await;
    }
}
