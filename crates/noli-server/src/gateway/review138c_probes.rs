use super::*;

async fn deliver_author(receiver: &Node, sender: &Node, min: u64, max: u64) {
    let author = sender.accounts.origin.to_string();
    let ops = sender.replica.transaction(move |db, _, _| {
        let mut q = db.prepare("SELECT author,seq FROM replica_ops WHERE author=?1 AND domain='gateway.secrets' AND seq>?2 AND seq<=?3 ORDER BY seq")?;
        let ids = q.query_map(rusqlite::params![author, sync::sql_number(min)?, sync::sql_number(max)?], |r| Ok(noli_gateway::replica::OpId { author: r.get(0)?, seq: sync::row_number(r, 1)? }))?.collect::<rusqlite::Result<Vec<_>>>()?;
        ids.into_iter().map(|id| Ok(journal::operation(db, &id)?.unwrap())).collect::<noli_gateway::replica::Result<Vec<_>>>()
    }).await.unwrap();
    let peer = sender.accounts.origin.to_string();
    receiver
        .replica
        .transaction(move |db, membership, _| {
            let envelope = noli_gateway::replica::Envelope {
                protocol: noli_gateway::replica::exchange::PROTOCOL,
                group: membership.group.clone(),
                sender: peer.clone(),
                frontier: Default::default(),
                authors: Default::default(),
                operations: ops,
                more: false,
            };
            journal::receive(db, membership, &peer, &envelope, now_ms())?;
            sync::apply_pending(db, membership)
        })
        .await
        .unwrap();
}

#[tokio::test]
async fn review138c_reenable_before_deferred_withdrawal_survives_catchup() {
    for replacement_early in [false, true] {
        for needs_sign_in in [false, true] {
            let mock = MockNative::start().await;
            let [a, b, c] = fleet(&mock).await;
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
            b.accounts
                .update(
                    &record.id,
                    noli_gateway::auth::lifecycle::AccountUpdate {
                        sync: Some(SecretSyncScope::Fleet),
                        ..Default::default()
                    },
                )
                .await
                .unwrap();
            let reenable = b.replica.transaction(|db, _, _| {
            Ok(db.query_row("SELECT seq FROM replica_ops WHERE author='b' AND key LIKE 'reenable.%' ORDER BY seq DESC LIMIT 1", [], |r| sync::row_number(r, 0))?)
        }).await.unwrap();
            let head = b.head(&record.id).await;
            let status = SecretOp::NeedsSignIn {
                account_id: record.id.to_string(),
                version: sync::seal::Version {
                    sequence: head.version.sequence + 1,
                    ..head.version
                },
                holder: head.author,
            };
            if needs_sign_in {
                b.replica
                    .append(
                        Domain::Secrets,
                        status.key(),
                        serde_json::to_value(status).unwrap(),
                    )
                    .await
                    .unwrap();
            }
            let dependent_end = b
                .replica
                .transaction(|db, _, _| {
                    Ok(db.query_row(
                        "SELECT MAX(seq) FROM replica_ops WHERE author='b'",
                        [],
                        |r| sync::row_number(r, 0),
                    )?)
                })
                .await
                .unwrap();
            let independent = b
                .accounts
                .save(
                    ProviderFamily::OpenAi,
                    Channel::ApiKey { workspace_id: None },
                    "Independent".into(),
                    SecretSyncScope::Fleet,
                    SecretMaterial::ApiKey("synthetic-independent".to_owned().into()),
                    None,
                )
                .await
                .unwrap();
            // Exercise both split and whole author pages before the referenced generation.
            deliver_author(&c, &b, 0, reenable).await;
            if replacement_early {
                deliver_author(&c, &b, reenable, i64::MAX as u64).await;
            }
            c.replica
            .transaction(move |db, _, _| {
                assert!(!db.query_row(
                    "SELECT EXISTS(SELECT 1 FROM replica_applied WHERE author='b' AND seq>=?1 AND seq<=?2)",
                    rusqlite::params![sync::sql_number(reenable)?, sync::sql_number(dependent_end)?],
                    |row| row.get::<_, bool>(0)
                )?);
                Ok(())
            })
            .await
            .unwrap();
            let c = restart(c, &mock);
            c.sync.tick().await.unwrap();
            if replacement_early {
                assert!(c.accounts.access.access(&independent.id).await.is_ok());
            }
            deliver_author(&c, &a, 0, i64::MAX as u64).await;
            c.sync.tick().await.unwrap();
            if !replacement_early {
                deliver_author(&c, &b, reenable, i64::MAX as u64).await;
            }
            c.sync.tick().await.unwrap();
            let projected = c
                .accounts
                .accounts
                .get(&record.id)
                .expect("explicit Fleet reenable was lost before its deferred withdrawal");
            assert_eq!(projected.sync, SecretSyncScope::Fleet);
            if needs_sign_in {
                assert!(matches!(projected.state, AccountState::NeedsSignIn { .. }));
            } else {
                assert!(c.accounts.access.access(&record.id).await.is_ok());
            }
            assert!(
                c.accounts
                    .vault
                    .get(&record.secret)
                    .await
                    .unwrap()
                    .is_some()
            );
            assert!(c.accounts.access.access(&independent.id).await.is_ok());
        }
    }
}

