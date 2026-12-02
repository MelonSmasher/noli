#![allow(clippy::unwrap_used, clippy::expect_used)]
use ed25519_dalek::SigningKey;
use noli_gateway::accounts::{AccountRecord, AccountState, SecretSyncScope};
use noli_gateway::auth::{SecretMaterial, SecretRef};
use noli_gateway::ids::{AccountId, MachineId};
use noli_gateway::ledger::store::GatewayStore;
use noli_gateway::provider::{Channel, ProviderFamily};
use noli_gateway::replica::{Authority, Domain, Envelope, Member, domains, exchange, journal};
use noli_gateway::secrets_sync::{
    self as sync, SecretOp,
    lease::{Lease, LeaseBook, PULL_MS, TTL_MS},
    seal::{self, MachineKey, Version},
};
use std::collections::{BTreeMap, BTreeSet};

fn account() -> AccountRecord {
    let id = AccountId::generate();
    AccountRecord {
        secret: SecretRef::for_account(&id),
        id,
        family: ProviderFamily::OpenAi,
        channel: Channel::ApiKey { workspace_id: None },
        label: "Personal".into(),
        plan: None,
        state: AccountState::Ready,
        origin: MachineId::new("a"),
        sync: SecretSyncScope::Fleet,
        created_ms: 1,
        updated_ms: 1,
    }
}
#[test]
fn sealed_oauth_preserves_actual_grants_including_unknown_and_known_empty() {
    use noli_gateway::auth::{GrantedScopes, OAuthTokenSet};
    let key = MachineKey::generate().unwrap();
    let recipients = BTreeMap::from([("a".into(), key.public())]);
    let record = account();
    for scopes in [GrantedScopes::Unknown, GrantedScopes::Known(Default::default()), GrantedScopes::Known(["user:inference".into()].into_iter().collect())] {
        let material = SecretMaterial::OAuth(OAuthTokenSet {
            access: "synthetic-access".to_owned().into(), refresh: Some("synthetic-refresh".to_owned().into()),
            expires_ms: 42, id_token: None, extra: Default::default(), scopes: scopes.clone(),
        });
        let envelope = seal::seal("fleet", "a", Version { epoch: 1, sequence: 1 },
            seal::SecretPayload::<()>::Inference { account: &record, material: &material }, &recipients).unwrap();
        let seal::OpenedSecret::Inference { material, .. } = seal::unseal::<()>("fleet", "a", &key, &envelope).unwrap() else { panic!("inference fixture"); };
        assert!(matches!(material, SecretMaterial::OAuth(tokens) if tokens.scopes == scopes));
    }
}

#[test]
fn three_node_seal_unseal_revocation_aad_and_plaintext_canary() {
    let keys = [
        MachineKey::generate().unwrap(),
        MachineKey::generate().unwrap(),
        MachineKey::generate().unwrap(),
    ];
    let recipients = BTreeMap::from([
        ("a".into(), keys[0].public()),
        ("b".into(), keys[1].public()),
        ("c".into(), keys[2].public()),
    ]);
    let record = account();
    let canary = zeroize::Zeroizing::new(uuid::Uuid::new_v4().to_string());
    let secret = SecretMaterial::ApiKey(canary.clone());
    let first = seal::seal(
        "fleet",
        "a",
        Version {
            epoch: 1,
            sequence: 1,
        },
        seal::SecretPayload::<()>::Inference { account: &record, material: &secret },
        &recipients,
    )
    .unwrap();
    for (name, key) in ["a", "b", "c"].into_iter().zip(&keys) {
        let seal::OpenedSecret::Inference { account: decoded, material } = seal::unseal::<()>("fleet", name, key, &first).unwrap() else { panic!("wrong secret domain"); };
        assert_eq!(decoded, record);
        assert!(matches!(material, SecretMaterial::ApiKey(value) if value == canary));
    }
    for field in 0..5 {
        let mut altered = first.clone();
        match field {
            0 => altered.version.epoch += 1,
            1 => altered.author = "b".into(),
            2 => altered.account_id = AccountId::generate().to_string(),
            3 => altered.recipients[1].sealed_key.nonce[0] ^= 1,
            _ => altered.ciphertext[0] ^= 1,
        }
        assert!(seal::unseal::<()>("fleet", "b", &keys[1], &altered).is_err());
    }
    assert!(seal::unseal::<()>("other", "b", &keys[1], &first).is_err());
    let mut local = record.clone();
    local.sync = SecretSyncScope::ThisMachine;
    assert!(
        seal::seal(
            "fleet",
            "a",
            Version {
                epoch: 1,
                sequence: 2
            },
            seal::SecretPayload::<()>::Inference { account: &local, material: &secret },
            &recipients
        )
        .is_err()
    );

    let dir = tempfile::tempdir().unwrap();
    let store = GatewayStore::open(dir.path()).unwrap();
    let signer = SigningKey::from_bytes(&[1; 32]);
    let authority = Authority {
        group: "fleet".into(),
        local_author: "a".into(),
        local_key: signer.verifying_key(),
        members: BTreeMap::from([
            (
                "mesh-b".into(),
                Member {
                    transport: "mesh-b".into(),
                    author: "b".into(),
                    key: SigningKey::from_bytes(&[2; 32]).verifying_key(),
                },
            ),
            (
                "mesh-c".into(),
                Member {
                    transport: "mesh-c".into(),
                    author: "c".into(),
                    key: SigningKey::from_bytes(&[3; 32]).verifying_key(),
                },
            ),
        ]),
    };
    let envelope = first.clone();
    let publics = recipients.clone();
    let id = record.id.to_string();
    let exported = store.write_blocking(move |db| {
        domains::offer_defaults(db, &authority, 1).unwrap();
        for (author, public) in publics { db.execute("INSERT INTO secret_sync_keys(group_id,author,public_key) VALUES ('fleet',?1,?2)", rusqlite::params![author, public.as_slice()]).unwrap(); }
        domains::set_grant(db, &authority, "mesh-c", Domain::Secrets, false, 2).unwrap();
        // A paired machine exchanges offers before signing (`journal::signing_paused`).
        let offer = Envelope { protocol: exchange::PROTOCOL, group: "fleet".into(), sender: "b".into(),
            frontier: BTreeMap::from([(Domain::Secrets, BTreeMap::new())]),
            authors: BTreeMap::from([(Domain::Secrets, BTreeSet::from(["b".to_owned()]))]),
            operations: Vec::new(), more: false };
        journal::receive(db, &authority, "mesh-b", &offer, 2).unwrap();
        let authorized = sync::recipients(db, &authority).unwrap();
        assert_eq!(authorized.len(), 2);
        assert!(!authorized.contains_key("c"));
        for value in [SecretOp::Lease(Lease::initial(id, "a".into(), 1)), SecretOp::Envelope(envelope)] {
            let op = journal::append(db, &authority, &signer, Domain::Secrets, value.key(), serde_json::to_value(value).unwrap(), 3).unwrap();
            journal::apply_with(db, &authority, &op.id, sync::apply).unwrap();
        }
        let json: String = db.query_row("SELECT json_group_array(payload_json) FROM replica_ops", [], |row| row.get(0)).unwrap();
        Ok((authorized, json))
    }).unwrap();
    let next = seal::seal(
        "fleet",
        "a",
        Version {
            epoch: 1,
            sequence: 2,
        },
        seal::SecretPayload::<()>::Inference { account: &record, material: &secret },
        &exported.0,
    )
    .unwrap();
    assert!(seal::unseal::<()>("fleet", "c", &keys[2], &next).is_err());
    assert!(!exported.1.contains(canary.as_str()));
    assert!(
        !serde_json::to_string(&next)
            .unwrap()
            .contains(canary.as_str())
    );
    assert!(
        canary
            .as_bytes()
            .windows(canary.len())
            .any(|part| part == canary.as_bytes()),
        "canary positive control"
    );
    for entry in std::fs::read_dir(dir.path().join("gateway")).unwrap() {
        let bytes = std::fs::read(entry.unwrap().path()).unwrap();
        assert!(
            !bytes
                .windows(canary.len())
                .any(|part| part == canary.as_bytes()),
            "plaintext reached gateway DB/WAL"
        );
    }
}
#[test]
fn three_node_lease_partition_takeover_and_tie_converge() {
    let record = account();
    let lease = Lease::initial(record.id.to_string(), "a".into(), 0);
    let mut nodes = [
        LeaseBook::default(),
        LeaseBook::default(),
        LeaseBook::default(),
    ];
    for node in &mut nodes {
        node.observe(lease.clone()).unwrap();
        node.unreachable("a", 0);
    }
    assert!(
        nodes[1]
            .takeover(record.id.as_str(), "b", TTL_MS, TTL_MS, TTL_MS)
            .is_none()
    );
    assert!(
        nodes[1]
            .takeover(
                record.id.as_str(),
                "b",
                TTL_MS + PULL_MS + 2,
                TTL_MS + 1,
                TTL_MS + 1
            )
            .is_none()
    );
    nodes[1].reachable("a");
    assert!(
        nodes[1]
            .takeover(record.id.as_str(), "b", 0, TTL_MS + 1, TTL_MS + 1)
            .is_none()
    );
    nodes[1].unreachable("a", 0);
    let b = nodes[1]
        .takeover(record.id.as_str(), "b", 0, TTL_MS + 1, TTL_MS + 1)
        .unwrap();
    let c = nodes[2]
        .takeover(record.id.as_str(), "c", 0, TTL_MS + 1, TTL_MS + 1)
        .unwrap();
    nodes[1].observe(b.clone()).unwrap();
    nodes[2].observe(c.clone()).unwrap();
    for node in &mut nodes {
        node.observe(c.clone()).unwrap();
        node.observe(b.clone()).unwrap();
    }
    for node in &nodes {
        assert_eq!(node.get(record.id.as_str()).unwrap().holder, "b");
        assert_eq!(node.get(record.id.as_str()).unwrap().epoch, 2);
    }
    let high = Lease {
        epoch: 3,
        holder: "c".into(),
        ..c
    };
    for node in &mut nodes {
        node.observe(high.clone()).unwrap();
        assert!(!node.observe(b.clone()).unwrap());
    }
    assert!(sync::newer(
        Version {
            epoch: 3,
            sequence: 1
        },
        "c",
        Version {
            epoch: 2,
            sequence: 900
        },
        "b"
    ));
}
#[test]
fn replicated_secret_schema_is_closed_and_material_cannot_deserialize() {
    let schema = serde_json::to_value(schemars::schema_for!(SecretOp)).unwrap();
    fn closed(value: &serde_json::Value) {
        if let Some(object) = value.as_object() {
            if object.get("type").and_then(|v| v.as_str()) == Some("object") {
                assert_eq!(
                    object.get("additionalProperties"),
                    Some(&serde_json::Value::Bool(false))
                );
            }
            for value in object.values() {
                closed(value);
            }
        } else if let Some(array) = value.as_array() {
            for value in array {
                closed(value);
            }
        }
    }
    closed(&schema);
    let text = serde_json::to_string(&schema).unwrap();
    for forbidden in [
        "SecretMaterial",
        "OAuthTokenSet",
        "refresh_token",
        "access_token",
        "private_key",
    ] {
        assert!(!text.contains(forbidden));
    }
    assert!(serde_json::from_value::<SecretOp>(serde_json::json!({"kind":"key","instance_id":"a","public_key":vec![0;32],"material":"canary"})).is_err());
}

#[test]
fn grant_author_sequence_supersedes_revoke_and_rejects_replay() {
    let dir = tempfile::tempdir().unwrap();
    let store = GatewayStore::open(dir.path()).unwrap();
    store
        .write_blocking(|db| {
            let signer = SigningKey::from_bytes(&[42; 32]);
            let authority = Authority {
                group: "fleet".into(),
                local_author: "a".into(),
                local_key: signer.verifying_key(),
                members: BTreeMap::new(),
            };
            sync::set_local_grant(db, &authority, &signer, "b", false).unwrap();
            let old = sync::revocations(db, &authority, false)
                .unwrap()
                .pop()
                .unwrap()
                .1;
            sync::set_local_grant(db, &authority, &signer, "b", true).unwrap();
            assert!(sync::revocations(db, &authority, false).unwrap().is_empty());
            let old = journal::operation(db, &old).unwrap().unwrap();
            let tx = db.transaction().unwrap();
            sync::apply(&tx, &old).unwrap();
            tx.commit().unwrap();
            assert!(sync::revocations(db, &authority, false).unwrap().is_empty());
            sync::set_local_grant(db, &authority, &signer, "b", false).unwrap();
            assert_eq!(sync::revocations(db, &authority, false).unwrap().len(), 1);
            Ok(())
        })
        .unwrap();
}

#[test]
fn withdrawal_is_generation_bound_and_only_authorized_scope_can_republish() {
    for (native, retain_local) in [(false, false), (false, true), (true, false), (true, true)] {
        for withdrawal_first in [false, true] {
            let dir = tempfile::tempdir().unwrap();
            let store = GatewayStore::open(dir.path()).unwrap();
            store
                .write_blocking(move |db| {
                    let signer = SigningKey::from_bytes(&[1; 32]);
                    let authority = Authority {
                        group: "fleet".into(),
                        local_author: "a".into(),
                        local_key: signer.verifying_key(),
                        members: BTreeMap::new(),
                    };
                    let record = account();
                    let id = if native { seal::forge_account_id(record.id.as_str()) } else { record.id.to_string() };
                    let key = MachineKey::generate().unwrap();
                    let material = SecretMaterial::ApiKey("synthetic-withdrawal".to_owned().into());
                    let native_material = zeroize::Zeroizing::new("synthetic-native-withdrawal".to_owned());
                    let payload = || if native {
                        seal::SecretPayload::Forge { account_id: &id, payload: &native_material }
                    } else {
                        seal::SecretPayload::Inference { account: &record, material: &material }
                    };
                    let recipients = BTreeMap::from([("a".into(), key.public())]);
                    let lease = Lease {
                        epoch: 50,
                        ..Lease::initial(id.clone(), "a".into(), 1)
                    };
                    let envelope = seal::seal(
                        "fleet",
                        "a",
                        Version {
                            epoch: 50,
                            sequence: 1,
                        },
                        payload(),
                        &recipients,
                    )
                    .unwrap();
                    for invalid in ["forge:", "forge:actor", "other:00000000-0000-0000-0000-000000000000", "forge:forge:00000000-0000-0000-0000-000000000000", "forge:urn:uuid:00000000-0000-0000-0000-000000000000"] {
                        assert!(Lease::initial(invalid.into(), "a".into(), 1).validate().is_err());
                        let mut malformed = envelope.clone(); malformed.account_id = invalid.into();
                        let malformed = SecretOp::Envelope(malformed);
                        assert!(malformed.validate("a", &malformed.key()).is_err());
                    }
                    let decoded = seal::unseal::<zeroize::Zeroizing<String>>("fleet", "a", &key, &envelope).unwrap();
                    assert_eq!(matches!(decoded, seal::OpenedSecret::Forge { .. }), native);
                    let mut append = |value: SecretOp| {
                        journal::append(
                            db,
                            &authority,
                            &signer,
                            Domain::Secrets,
                            value.key(),
                            serde_json::to_value(value).unwrap(),
                            1,
                        )
                        .unwrap()
                    };
                    let lease = append(SecretOp::Lease(lease));
                    let old = append(SecretOp::Envelope(envelope));
                    let status = append(SecretOp::NeedsSignIn { account_id: id.clone(), version: Version { epoch: 50, sequence: 1 }, holder: "a".into() });
                    // The envelope identity, not a caller-chosen epoch, grants authority.
                    let removal = append(SecretOp::Withdraw {
                        account_id: id.clone(),
                        version: Version {
                            epoch: 2,
                            sequence: 1,
                        },
                        retain_local,
                        generation: Some(old.id.clone()),
                    });
                    journal::apply_with(db, &authority, &lease.id, sync::apply).unwrap();
                    // Only a currently projected generation can authorize removal.
                    if withdrawal_first {
                        assert!(matches!(
                            journal::apply_with(db, &authority, &removal.id, sync::apply),
                            Err(noli_gateway::replica::ReplicaError::MissingContext)
                        ));
                    }
                    journal::apply_with(db, &authority, &old.id, sync::apply).unwrap();
                    journal::apply_with(db, &authority, &status.id, sync::apply).unwrap();
                    journal::apply_with(db, &authority, &removal.id, sync::apply).unwrap();
                    journal::apply_with(db, &authority, &old.id, sync::apply).unwrap();
                    assert!(
                        sync::head(db, "fleet", &id)
                            .unwrap()
                            .is_none()
                    );
                    let fresh = seal::seal(
                        "fleet",
                        "a",
                        Version {
                            epoch: 51,
                            sequence: 1,
                        },
                        payload(),
                        &recipients,
                    )
                    .unwrap();
                    for value in [
                        SecretOp::Reenable {
                            account_id: id.clone(),
                            withdrawal: removal.id.clone(),
                        },
                        SecretOp::Lease(Lease {
                            epoch: 51,
                            ..Lease::initial(id.clone(), "a".into(), 2)
                        }),
                        SecretOp::Envelope(fresh),
                    ] {
                        let op = journal::append(
                            db,
                            &authority,
                            &signer,
                            Domain::Secrets,
                            value.key(),
                            serde_json::to_value(value).unwrap(),
                            2,
                        )
                        .unwrap();
                        journal::apply_with(db, &authority, &op.id, sync::apply).unwrap();
                    }
                    assert_eq!(
                        sync::head(db, "fleet", &id)
                            .unwrap()
                            .is_some(),
                        retain_local
                    );
                    let tx = db.transaction().unwrap();
                    sync::apply(&tx, &removal).unwrap();
                    sync::apply(&tx, &old).unwrap();
                    assert_eq!(
                        sync::head(&tx, "fleet", &id)
                            .unwrap()
                            .is_some(),
                        retain_local
                    );
                    tx.commit().unwrap();
                    let journal: String = db.query_row("SELECT json_group_array(payload_json) FROM replica_ops", [], |row| row.get(0)).unwrap();
                    assert!(!journal.contains(native_material.as_str()));
                    Ok(())
                })
                .unwrap();
        }
    }
}

#[test]
fn pending_withdrawals_do_not_hide_later_ready_pages() {
    let dir = tempfile::tempdir().unwrap();
    let store = GatewayStore::open(dir.path()).unwrap();
    let signer = SigningKey::from_bytes(&[1; 32]);
    let authority = Authority {
        group: "fleet".into(),
        local_author: "a".into(),
        local_key: signer.verifying_key(),
        members: BTreeMap::new(),
    };
    store.write_blocking(move |db| {
        for _ in 0..=noli_gateway::replica::exchange::MAX_PAGE_OPS {
            let value = SecretOp::Withdraw {
                account_id: AccountId::generate().to_string(),
                version: Version { epoch: 2, sequence: 1 },
                generation: Some(noli_gateway::replica::OpId { author: "b".into(), seq: 1 }),
                retain_local: false,
            };
            let mut op = journal::append(db, &authority, &signer, Domain::Secrets, value.key(), serde_json::to_value(value).unwrap(), 1).unwrap();
            // Signed foreign observations may be absent locally (e.g. after regrant).
            op.context.insert("b".into(), 1);
            op.sign(&signer).unwrap();
            db.execute("UPDATE replica_ops SET context_json=?1,signature=?2 WHERE author=?3 AND seq=?4", rusqlite::params![serde_json::to_string(&op.context).unwrap(), op.signature, op.id.author, sync::sql_number(op.id.seq).unwrap()]).unwrap();
        }
        let value = SecretOp::Key { instance_id: "a".into(), public_key: [7; 32] };
        let ready = journal::append(db, &authority, &signer, Domain::Secrets, value.key(), serde_json::to_value(value).unwrap(), 1).unwrap();
        sync::apply_pending(db, &authority).unwrap();
        assert!(db.query_row("SELECT EXISTS(SELECT 1 FROM replica_applied WHERE author=?1 AND seq=?2)", rusqlite::params![ready.id.author, sync::sql_number(ready.id.seq).unwrap()], |row| row.get::<_, bool>(0)).unwrap());
        assert_eq!(db.query_row("SELECT COUNT(*) FROM replica_applied", [], |row| row.get::<_, i64>(0)).unwrap(), 1);
        Ok(())
    }).unwrap();
}
