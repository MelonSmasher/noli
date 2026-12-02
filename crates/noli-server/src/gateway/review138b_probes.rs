use super::*;

#[tokio::test]
async fn review138b_withdrawal_before_foreign_generation_is_not_lost() {
    let mock = MockNative::start().await;
    let [a, b, mut c] = fleet(&mock).await;
    let record = login(&a, &mock).await;
    exchange(&a, &b).await;
    b.accounts.remove(&record.id, true).await.unwrap();
    let id = record.id.to_string();
    let removed = b
        .replica
        .transaction(move |db, membership, _| {
            Ok(sync::withdrawal(db, &membership.group, &id)?
                .unwrap()
                .operation)
        })
        .await
        .unwrap();
    // C has the three members' initial key/grant history, but not A's new account.
    // Deliver B's author-ordered history first, which receipt explicitly permits.
    for sender in [&b, &a] {
        let author = sender.accounts.origin.to_string();
        let ops = sender.replica.transaction(move |db, _, _| {
            let mut q = db.prepare("SELECT author,seq FROM replica_ops WHERE author=?1 AND domain='gateway.secrets' ORDER BY seq")?;
            let ids = q.query_map([author], |r| Ok(noli_gateway::replica::OpId { author: r.get(0)?, seq: sync::row_number(r, 1)? }))?.collect::<rusqlite::Result<Vec<_>>>()?;
            ids.into_iter().map(|id| Ok(journal::operation(db, &id)?.unwrap())).collect::<noli_gateway::replica::Result<Vec<_>>>()
        }).await.unwrap();
        let peer = sender.accounts.origin.to_string();
        c.replica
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
        if sender.accounts.origin == b.accounts.origin {
            let removed = removed.clone();
            c.replica
                .transaction(move |db, _, _| {
                    assert!(!db.query_row(
                        "SELECT EXISTS(SELECT 1 FROM replica_applied WHERE author=?1 AND seq=?2)",
                        rusqlite::params![removed.author, sync::sql_number(removed.seq)?],
                        |row| row.get::<_, bool>(0)
                    )?);
                    Ok(())
                })
                .await
                .unwrap();
            c = restart(c, &mock);
            c.sync.tick().await.unwrap();
        }
    }
    c.sync.tick().await.unwrap();
    assert_removed(&c, &record).await;
}

#[tokio::test]
async fn review138b_bad_ciphertext_does_not_stall_other_accounts() {
    let mock = MockNative::start().await;
    let [a, b] = pair(&mock).await;
    let record = login(&a, &mock).await;
    let id = record.id.to_string();
    a.replica
        .transaction(move |db, membership, signer| {
            let mut envelope = sync::head(db, &membership.group, &id)?.unwrap();
            envelope.version.sequence += 1;
            envelope.ciphertext[0] ^= 1;
            let value = SecretOp::Envelope(envelope);
            let op = journal::append(
                db,
                membership,
                signer,
                Domain::Secrets,
                value.key(),
                serde_json::to_value(value)?,
                now_ms(),
            )?;
            journal::apply_with(db, membership, &op.id, sync::apply)?;
            Ok(())
        })
        .await
        .unwrap();
    let independent = a
        .accounts
        .save(
            ProviderFamily::OpenAi,
            Channel::ApiKey { workspace_id: None },
            "Independent".into(),
            SecretSyncScope::Fleet,
            SecretMaterial::ApiKey("synthetic-review-account".to_owned().into()),
            None,
        )
        .await
        .unwrap();
    receive_only(&b, &a).await;
    b.sync.tick().await.unwrap();
    assert!(b.accounts.access.access(&independent.id).await.is_ok());
}

#[tokio::test]
async fn review138b_regrant_catchup_does_not_resurrect_deleted_credential() {
    let mock = MockNative::start().await;
    let [a, b, c] = fleet(&mock).await;
    c.replica
        .set_grants(
            "a".into(),
            vec![noli_ui_api::gateway::GatewayDomain::Secrets],
            false,
        )
        .await
        .unwrap();
    let record = login(&a, &mock).await;
    exchange(&a, &b).await;
    b.accounts.remove(&record.id, true).await.unwrap();
    receive_only(&c, &b).await;
    c.sync.tick().await.unwrap();
    assert_removed(&c, &record).await;
    c.replica
        .set_grants(
            "a".into(),
            vec![noli_ui_api::gateway::GatewayDomain::Secrets],
            true,
        )
        .await
        .unwrap();
    receive_only(&c, &b).await;
    c.sync.tick().await.unwrap();
    assert_removed(&c, &record).await;
}

#[tokio::test]
async fn review138b_new_generationless_withdrawal_has_no_authority() {
    let mock = MockNative::start().await;
    let [a, b] = pair(&mock).await;
    let record = login(&a, &mock).await;
    exchange(&a, &b).await;
    let id = record.id.to_string();
    b.replica
        .transaction(move |db, membership, signer| {
            let value = SecretOp::Withdraw {
                account_id: id,
                version: sync::seal::Version {
                    epoch: 50,
                    sequence: 1,
                },
                generation: None,
                retain_local: false,
            };
            let op = journal::append(
                db,
                membership,
                signer,
                Domain::Secrets,
                value.key(),
                serde_json::to_value(value)?,
                now_ms(),
            )?;
            journal::apply_with(db, membership, &op.id, sync::apply)?;
            Ok(())
        })
        .await
        .unwrap();
    exchange(&a, &b).await;
    for node in [&a, &b] {
        assert!(node.accounts.access.access(&record.id).await.is_ok());
        let id = record.id.to_string();
        node.replica
            .transaction(move |db, membership, _| {
                assert!(sync::withdrawal(db, &membership.group, &id)?.is_none());
                Ok(())
            })
            .await
            .unwrap();
    }
}
