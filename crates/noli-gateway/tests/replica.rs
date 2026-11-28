#![allow(clippy::unwrap_used, clippy::expect_used)]
use std::collections::BTreeMap;

use ed25519_dalek::SigningKey;
use noli_gateway::replica::{
    Authority, Domain, Envelope, Member, OpId, Operation, ReplicaError, domains, exchange, journal,
    projects::{self, ProjectIcon, ProjectMetadata},
    serve,
};
use rusqlite::Connection;
use serde_json::json;
use tempfile::TempDir;

struct Node {
    dir: TempDir,
    db: Connection,
    key: SigningKey,
    auth: Authority,
}

impl Node {
    fn new(id: &str, seed: u8) -> Self {
        let dir = tempfile::tempdir().unwrap();
        drop(noli_gateway::ledger::store::GatewayStore::open(dir.path()).unwrap());
        let db = Connection::open(dir.path().join("gateway/gateway.db")).unwrap();
        db.execute_batch("PRAGMA journal_mode=WAL; PRAGMA foreign_keys=ON;")
            .unwrap();
        let key = SigningKey::from_bytes(&[seed; 32]);
        let auth = Authority {
            group: "fleet".into(),
            local_author: id.into(),
            local_key: key.verifying_key(),
            members: BTreeMap::new(),
        };
        Self { dir, db, key, auth }
    }

    fn authorize(&mut self, other: &Node) {
        self.auth.members.insert(
            other.auth.local_author.clone(),
            Member {
                transport: other.auth.local_author.clone(),
                author: other.auth.local_author.clone(),
                key: other.key.verifying_key(),
            },
        );
        domains::offer_defaults(&self.db, &self.auth, 0).unwrap();
    }

    fn append(&mut self, domain: Domain, key: &str, payload: serde_json::Value) -> Operation {
        journal::append(
            &mut self.db,
            &self.auth,
            &self.key,
            domain,
            key.into(),
            payload,
            1,
        )
        .unwrap()
    }

    fn usage(&mut self, attempt: &str) -> Operation {
        self.append(
            Domain::Usage,
            attempt,
            json!({"origin":self.auth.local_author,"attempt_id":attempt,"record": usage_record(&self.auth.local_author)}),
        )
    }

    fn policy(&mut self, value: u32) -> Operation {
        self.append(
            Domain::Policy,
            "/accounts/account/weight",
            json!({"profile":"fleet","desired":{"mode":"set","value":value}}),
        )
    }

    fn page_for(&self, receiver: &Self) -> Envelope {
        exchange::page(
            &self.db,
            &self.auth,
            &receiver.auth.local_author,
            &journal::frontiers(&receiver.db).unwrap(),
            &exchange::author_offers(&receiver.db, &receiver.auth, &self.auth.local_author)
                .unwrap(),
        )
        .unwrap()
    }

    /// The host's own page to a peer (`outgoing`, watch replies):
    /// from the receipt this node stored for it, not the peer's live journal.
    fn page_from_receipt(&self, receiver: &Self) -> Envelope {
        let peer = &receiver.auth.local_author;
        exchange::page(
            &self.db,
            &self.auth,
            peer,
            &journal::peer_frontier(&self.db, peer).unwrap(),
            &journal::peer_authors(&self.db, peer).unwrap(),
        )
        .unwrap()
    }

    fn receive(&mut self, sender: &str, envelope: &Envelope) -> usize {
        journal::receive(&mut self.db, &self.auth, sender, envelope, 2).unwrap()
    }

    fn apply(&mut self) -> usize {
        let mut count = 0;
        loop {
            let mut progress = false;
            for domain in [Domain::Usage, Domain::Policy, Domain::Serve, Domain::UsageProjects] {
                for id in journal::ready(&self.db, &self.auth, domain, 256).unwrap() {
                    if journal::apply_builtin(&mut self.db, &self.auth, &id).unwrap() {
                        count += 1;
                        progress = true;
                    }
                }
            }
            if !progress {
                break;
            }
        }
        count
    }

    fn restart(&mut self) {
        self.db = Connection::open(self.dir.path().join("gateway/gateway.db")).unwrap();
        self.db.execute_batch("PRAGMA foreign_keys=ON;").unwrap();
    }

    fn count(&self, table: &str) -> u64 {
        self.db
            .query_row(&format!("SELECT COUNT(*) FROM {table}"), [], |row| {
                row.get::<_, i64>(0)
            })
            .unwrap() as u64
    }
}

fn fleet() -> [Node; 3] {
    let mut a = Node::new("a", 1);
    let mut b = Node::new("b", 2);
    let mut c = Node::new("c", 3);
    a.authorize(&b);
    a.authorize(&c);
    b.authorize(&a);
    b.authorize(&c);
    c.authorize(&a);
    c.authorize(&b);
    // Paired machines exchange offers before signing: a journal that has
    // heard from no member signs nothing (`journal::signing_paused`).
    transfer(&a, &mut b);
    transfer(&a, &mut c);
    transfer(&b, &mut a);
    transfer(&b, &mut c);
    transfer(&c, &mut a);
    transfer(&c, &mut b);
    [a, b, c]
}

fn transfer(sender: &Node, receiver: &mut Node) -> usize {
    let mut total = 0;
    loop {
        let page = sender.page_for(receiver);
        total += receiver.receive(&sender.auth.local_author, &page);
        if !page.more {
            break;
        }
    }
    total
}

#[test]
fn three_nodes_converge_after_partition_and_restart_exactly_once() {
    let [mut a, mut b, mut c] = fleet();
    a.policy(1);
    b.policy(2);
    a.usage("attempt-a");
    b.usage("attempt-b");
    transfer(&a, &mut b);
    transfer(&b, &mut a);
    a.apply();
    b.apply();
    assert_eq!(journal::policy_conflicts(&a.db).unwrap().len(), 1);
    assert_eq!(
        journal::candidates(&a.db, "fleet", "/accounts/account/weight").unwrap(),
        journal::candidates(&b.db, "fleet", "/accounts/account/weight").unwrap()
    );
    // C remains offline while two peers edit; A resolves both concurrent heads.
    a.policy(3);
    for i in 0..300 {
        a.usage(&format!("offline-{i}"));
    }
    a.restart();
    assert_eq!(transfer(&a, &mut c), 305);
    c.restart();
    assert_eq!(c.apply(), 305);
    assert_eq!(transfer(&a, &mut c), 0);
    assert_eq!(c.apply(), 0);
    transfer(&c, &mut b);
    a.apply();
    b.apply();
    for node in [&a, &b, &c] {
        assert_eq!(node.count("fleet_attempts"), 302);
        assert_eq!(node.count("replica_applied"), 305);
        assert!(journal::policy_conflicts(&node.db).unwrap().is_empty());
        assert_eq!(
            journal::candidates(&node.db, "fleet", "/accounts/account/weight").unwrap()[0].payload
                ["desired"]["value"],
            3
        );
    }
    assert_eq!(
        journal::frontiers(&a.db).unwrap(),
        journal::frontiers(&c.db).unwrap()
    );
    let next = a.usage("after-restart");
    assert_eq!(next.id.seq, 304);
}

#[test]
fn crash_after_receive_before_ack_or_apply_does_not_lose_or_duplicate() {
    let [mut a, mut b, _] = fleet();
    let op = a.usage("one");
    let page = a.page_for(&b);
    assert_eq!(b.receive("a", &page), 1);
    b.restart(); // No acknowledgement reached A and no consumer ran.
    assert_eq!(b.receive("a", &page), 0);
    assert_eq!(b.apply(), 1);
    b.restart();
    assert_eq!(b.receive("a", &page), 0);
    assert!(!journal::apply_builtin(&mut b.db, &b.auth, &op.id).unwrap());
    assert_eq!(b.count("fleet_attempts"), 1);
    assert_eq!(b.count("replica_ops"), 1);
    assert_eq!(b.count("replica_applied"), 1);
}

#[test]
fn lost_journal_takes_its_own_history_back_before_signing_again() {
    let [mut a, mut b, mut c] = fleet();
    a.policy(1);
    a.usage("before-loss");
    assert!(a.publish_projects(&[("project", &metadata("Alpha"))]));
    transfer(&a, &mut b);
    // A loses its gateway database; its native identity and membership remain.
    let mut a = Node::new("a", 1);
    a.authorize(&b);
    a.authorize(&c);
    let sign = |node: &mut Node| {
        journal::append(&mut node.db, &node.auth, &node.key, Domain::Policy, "/accounts/account/weight".into(),
            json!({"profile":"fleet","desired":{"mode":"set","value":9}}), 3)
    };
    let seed = |node: &mut Node| {
        noli_gateway::policy::replicate::seed_default(&mut node.db, &node.auth, &node.key,
            noli_gateway::policy::ModelRef::new("ready"), 3)
    };
    // Until a member answers, a lost journal looks like a new machine: a
    // fresh sequence 1 would collide with the history B already holds.
    assert!(matches!(sign(&mut a), Err(ReplicaError::Recovering)));
    // B's offer shows it holds more of A's own history than A does.
    let mut offer = b.page_for(&a);
    offer.operations.clear();
    offer.more = false;
    a.receive("b", &offer);
    assert!(matches!(sign(&mut a), Err(ReplicaError::Recovering)));
    // Routing's default seed must not fail, nor write over the fleet's roles.
    assert!(matches!(seed(&mut a), Ok(false)));
    assert_eq!(a.count("replica_ops"), 0);
    // B returns A's own signed operations; A applies them like any other.
    assert_eq!(transfer(&b, &mut a), 3);
    a.apply();
    assert_eq!(a.lookup(&[("a", "project")]), vec![row("a", "project", &metadata("Alpha"))]);
    assert!(!journal::signing_paused(&a.db, &a.auth).unwrap());
    // The next operation continues A's own chain: B accepts it, and C can
    // take A's whole history from A.
    assert_eq!(sign(&mut a).unwrap().id.seq, 4);
    assert_eq!(transfer(&a, &mut b), 1);
    assert_eq!(transfer(&a, &mut c), 4);
    assert_eq!(c.apply(), 4);
}

/// A member that signed after a peer lost its journal must page that peer from
/// what it advertises now. A receipt that only ever rose kept paging past what
/// the peer held, so it could chain none of the member's newer operations
/// (`MissingContext` rolled back every page) and it received nothing (cerana,
/// 2026-11-24).
#[test]
fn member_pages_a_lost_journal_from_what_it_now_holds() {
    let [mut a, mut b, c] = fleet();
    a.policy(1);
    a.usage("before-loss");
    b.usage("b-before-loss");
    transfer(&a, &mut b);
    transfer(&b, &mut a);
    // A's next envelope gives B a receipt that includes B's own operation.
    transfer(&a, &mut b);
    let mut a = Node::new("a", 1);
    a.authorize(&b);
    a.authorize(&c);
    // B signs past the receipt it holds for A.
    b.usage("b-after-loss");
    // A's handshake advertises the empty journal it holds now.
    let mut offer = a.page_for(&b);
    offer.operations.clear();
    offer.more = false;
    b.receive("a", &offer);
    let page = b.page_from_receipt(&a);
    assert!(!page.more);
    // A's own two operations come back with both of B's, each chain from its start.
    assert_eq!(a.receive("b", &page), 4);
    assert_eq!(a.apply(), 4);
    assert!(!journal::signing_paused(&a.db, &a.auth).unwrap());
}

#[test]
fn revoked_domain_author_and_forwarding_peer_are_checked_at_receive_and_apply() {
    let [mut a, mut b, mut c] = fleet();
    let op = a.usage("revoked");
    let original = a.page_for(&c);
    transfer(&a, &mut b);
    c.receive("a", &original);
    domains::set_grant(&c.db, &c.auth, "a", Domain::Usage, false, 3).unwrap();
    domains::offer_defaults(&c.db, &c.auth, 4).unwrap();
    assert!(!domains::has_grant(&c.db, "a", Domain::Usage).unwrap());
    assert!(matches!(
        journal::apply_builtin(&mut c.db, &c.auth, &op.id),
        Err(ReplicaError::Unauthorized)
    ));
    assert!(matches!(
        journal::receive(&mut c.db, &c.auth, "a", &original, 4),
        Err(ReplicaError::Unauthorized)
    ));
    let mut forwarded = original;
    forwarded.sender = "b".into();
    assert_eq!(
        journal::receive(&mut c.db, &c.auth, "b", &forwarded, 4).unwrap(),
        0
    );
    assert_eq!(c.count("replica_rejected"), 1);
    c.auth.members.remove("a");
    assert_eq!(
        journal::receive(&mut c.db, &c.auth, "b", &forwarded, 4).unwrap(),
        0
    );
    assert_eq!(c.count("replica_rejected"), 1);
    assert_eq!(c.count("replica_applied"), 0);
    // Revoking B's transport domain also rejects authorized A's relayed op.
    domains::set_grant(&b.db, &b.auth, "c", Domain::Usage, false, 5).unwrap();
    let mut relayed = forwarded;
    relayed.sender = "c".into();
    assert!(matches!(
        journal::receive(&mut b.db, &b.auth, "c", &relayed, 5),
        Err(ReplicaError::Unauthorized)
    ));
}

#[test]
fn unsigned_forged_cross_group_and_equivocating_operations_are_rejected_atomically() {
    let [mut a, mut b, _] = fleet();
    a.usage("first");
    a.usage("second");
    let valid = a.page_for(&b);
    for mutate in 0..4 {
        let mut forged = valid.clone();
        match mutate {
            0 => forged.operations[1].signature.clear(),
            1 => forged.operations[1].payload["record"]["cost_micros"] = json!(999),
            2 => forged.operations[1]
                .sign(&SigningKey::from_bytes(&[99; 32]))
                .unwrap(),
            _ => forged.operations[1].group = "other".into(),
        }
        assert!(journal::receive(&mut b.db, &b.auth, "a", &forged, 2).is_err());
        assert_eq!(b.count("replica_ops"), 0); // The preceding valid op rolled back too.
    }
    b.receive("a", &valid);
    let mut equivocation = valid;
    equivocation.operations[0].payload["record"]["cost_micros"] = json!(9);
    equivocation.operations[0].sign(&a.key).unwrap();
    assert!(matches!(
        journal::receive(&mut b.db, &b.auth, "a", &equivocation, 2),
        Err(ReplicaError::Equivocation)
    ));
}

#[test]
fn author_sequence_gaps_and_unsigned_foreign_observations_are_rejected() {
    let [mut a, mut b, _] = fleet();
    a.policy(1);
    a.policy(2);
    let mut page = a.page_for(&b);
    let first = page.operations.remove(0);
    assert!(matches!(
        journal::receive(&mut b.db, &b.auth, "a", &page, 2),
        Err(ReplicaError::MissingContext)
    ));
    page.operations.insert(0, first);
    page.operations[1].context.insert("not-a-member".into(), 99);
    assert!(journal::receive(&mut b.db, &b.auth, "a", &page, 2).is_err());
    assert_eq!(b.count("replica_ops"), 0);
}

#[test]
fn page_bounds_cover_counts_bytes_and_domain_isolation() {
    let [mut a, mut b, _] = fleet();
    for i in 0..257 {
        a.usage(&format!("attempt-{i}"));
    }
    let page = a.page_for(&b);
    assert_eq!(page.operations.len(), 256);
    assert!(page.more);
    assert!(serde_json::to_vec(&page.operations).unwrap().len() <= exchange::MAX_PAGE_BYTES);
    b.receive("a", &page);
    assert_eq!(a.page_for(&b).operations.len(), 1);
    let mut oversized = page;
    oversized.operations.push(oversized.operations[0].clone());
    assert!(matches!(
        journal::receive(&mut b.db, &b.auth, "a", &oversized, 3),
        Err(ReplicaError::TooLarge)
    ));
    let envelope = |size| {
        use noli_gateway::secrets_sync::{
            SecretOp,
            seal::{Recipient, SealedKey, SecretEnvelope, Version},
        };
        let account_id = noli_gateway::ids::AccountId::generate().to_string();
        let value = SecretOp::Envelope(SecretEnvelope {
            account_id: account_id.clone(),
            author: "a".into(),
            version: Version {
                epoch: 1,
                sequence: 1,
            },
            recipients: vec![Recipient {
                instance_id: "b".into(),
                sealed_key: SealedKey {
                    ephemeral: [1; 32],
                    nonce: [1; 12],
                    ciphertext: vec![1; 48],
                },
            }],
            nonce: [1; 12],
            ciphertext: vec![1; size],
        });
        (value.key(), serde_json::to_value(value).unwrap())
    };
    for _ in 0..2 {
        let (key, payload) = envelope(300_000);
        a.append(Domain::Secrets, &key, payload);
    }
    let page = a.page_for(&b);
    let secrets: Vec<_> = page
        .operations
        .iter()
        .filter(|op| op.domain == Domain::Secrets)
        .collect();
    assert_eq!(secrets.len(), 1);
    assert!(serde_json::to_vec(&secrets).unwrap().len() <= exchange::MAX_PAGE_BYTES);
    assert!(page.more);
    let mut forged = page.clone();
    forged.operations.push(secrets[0].clone());
    assert!(matches!(
        journal::receive(&mut b.db, &b.auth, "a", &forged, 4),
        Err(ReplicaError::TooLarge)
    ));
    let (oversized_key, oversized_payload) = envelope(exchange::MAX_PAGE_BYTES);
    assert!(matches!(
        journal::append(
            &mut a.db,
            &a.auth,
            &a.key,
            Domain::Secrets,
            oversized_key,
            oversized_payload,
            5
        ),
        Err(ReplicaError::TooLarge)
    ));
}

#[test]
fn revoked_domain_does_not_skip_its_history_when_other_domains_advance() {
    let [mut a, mut b, _] = fleet();
    a.usage("old");
    a.policy(1);
    domains::set_grant(&a.db, &a.auth, "b", Domain::Usage, false, 1).unwrap();
    transfer(&a, &mut b);
    assert_eq!(b.count("replica_ops"), 1);
    assert!(!journal::frontier(&b.db, Domain::Policy).unwrap().is_empty());
    assert!(journal::frontier(&b.db, Domain::Usage).unwrap().is_empty());
    domains::set_grant(&a.db, &a.auth, "b", Domain::Usage, true, 2).unwrap();
    assert_eq!(transfer(&a, &mut b), 1);
    b.apply();
    assert_eq!(b.count("fleet_attempts"), 1);
}

#[test]
fn usage_attempt_identity_is_idempotent_and_application_receipt_is_transactional() {
    let [mut a, _, _] = fleet();
    a.usage("same");
    a.usage("same");
    assert_eq!(a.apply(), 2);
    assert_eq!(a.count("fleet_attempts"), 1);
    let op = a.usage("transactional");
    a.db.execute_batch("CREATE TABLE effects (id TEXT PRIMARY KEY);")
        .unwrap();
    let result = journal::apply_with(&mut a.db, &a.auth, &op.id, |tx, _| {
        tx.execute("INSERT INTO effects VALUES ('once')", [])?;
        Err(ReplicaError::Invalid)
    });
    assert!(result.is_err());
    a.restart();
    assert_eq!(a.count("effects"), 0);
    assert!(
        journal::apply_with(&mut a.db, &a.auth, &op.id, |tx, _| {
            tx.execute("INSERT INTO effects VALUES ('once')", [])?;
            Ok(())
        })
        .unwrap()
    );
    assert!(
        !journal::apply_with(&mut a.db, &a.auth, &op.id, |_, _| panic!(
            "duplicate effect"
        ))
        .unwrap()
    );
    assert_eq!(a.count("effects"), 1);
}

fn served(selector: &str, label: &str) -> serde_json::Value {
    serde_json::to_value(serve::ServedModel {
        selector: selector.into(),
        label: label.into(),
        family: noli_gateway::ProviderFamily::Anthropic,
        protocol: noli_gateway::WireProtocol::AnthropicMessages,
        capabilities: Default::default(),
    })
    .unwrap()
}

#[test]
fn serve_offers_are_closed_typed_and_follow_the_serve_grant() {
    let [mut a, mut b, _] = fleet();
    // Serve is legacy-only: normal membership no longer grants it.
    assert!(domains::require_grant(&b.db, "a", Domain::Serve).is_err());
    domains::set_grant(&b.db, &b.auth, "a", Domain::Serve, true, 1).unwrap();
    domains::set_grant(&a.db, &a.auth, "b", Domain::Serve, true, 1).unwrap();
    let mut forged = served("m", "M");
    forged["account"] = json!("secret");
    let mut forged_caps = served("m", "M");
    forged_caps["capabilities"]["access_token"] = json!("secret");
    for (key, payload) in [
        ("grant", json!({"models":[]})),
        (serve::OFFER_KEY, json!({"enabled":true})),
        (serve::OFFER_KEY, json!({"models":{"m":"M"}})),
        (
            serve::OFFER_KEY,
            json!({"models":[served("m", "M")],"account":"secret"}),
        ),
        (serve::OFFER_KEY, json!({"models":[forged]})),
        (serve::OFFER_KEY, json!({"models":[forged_caps]})),
        (serve::OFFER_KEY, json!({"models":[served("m", "")]})),
        (
            serve::OFFER_KEY,
            json!({"models":[served("m", "M"), served("m", "N")]}),
        ),
    ] {
        assert!(
            journal::append(
                &mut a.db,
                &a.auth,
                &a.key,
                Domain::Serve,
                key.into(),
                payload,
                1
            )
            .is_err()
        );
    }
    a.append(
        Domain::Serve,
        serve::OFFER_KEY,
        json!({"models":[served("m1", "One")]}),
    );
    a.append(
        Domain::Serve,
        serve::OFFER_KEY,
        json!({"models":[served("m2", "Two")]}),
    );
    transfer(&a, &mut b);
    b.apply();
    let offers = serve::offers(&b.db, &b.auth).unwrap();
    assert_eq!(offers.len(), 1);
    assert_eq!(offers[0].transport, "a");
    assert!(offers[0].serves("m2") && !offers[0].serves("m1"));
    assert_eq!(offers[0].offer.models[0].label, "Two");
    domains::set_grant(&b.db, &b.auth, "a", Domain::Serve, false, 9).unwrap();
    assert!(serve::offers(&b.db, &b.auth).unwrap().is_empty());
}

#[test]
fn revoked_pending_history_cannot_starve_unrelated_ready_work() {
    let [mut a, mut b, mut c] = fleet();
    for i in 0..260 {
        a.usage(&format!("revoked-{i}"));
    }
    transfer(&a, &mut b);
    let live = c.usage("live");
    transfer(&c, &mut b);
    domains::set_grant(&b.db, &b.auth, "a", Domain::Usage, false, 8).unwrap();
    let ready = journal::ready(&b.db, &b.auth, Domain::Usage, 256).unwrap();
    assert_eq!(ready, vec![live.id.clone()]);
    assert!(journal::apply_builtin(&mut b.db, &b.auth, &live.id).unwrap());
    assert_eq!(b.count("fleet_attempts"), 1);
    assert!(
        journal::ready(&b.db, &b.auth, Domain::Usage, 256)
            .unwrap()
            .is_empty()
    );
}

#[test]
fn conflicting_usage_attempt_payload_is_rejected_before_durable_receipt() {
    let [mut a, mut b, _] = fleet();
    let first = a.usage("same");
    transfer(&a, &mut b);
    let mut conflict = first.clone();
    conflict.id.seq += 1;
    conflict
        .context
        .insert(first.id.author.clone(), first.id.seq);
    conflict.payload["record"]["cost_micros"] = json!(99);
    conflict.sign(&a.key).unwrap();
    let mut page = a.page_for(&b);
    page.operations = vec![conflict];
    assert!(matches!(
        journal::receive(&mut b.db, &b.auth, "a", &page, 9),
        Err(ReplicaError::Equivocation)
    ));
    assert_eq!(b.count("replica_ops"), 1);
    assert_eq!(b.apply(), 1);
}

#[test]
fn local_append_after_revocation_never_waits_for_unapplied_foreign_history() {
    for domain in [Domain::Usage, Domain::Policy] {
        let [mut a, mut b, _] = fleet();
        let revoked = if domain == Domain::Usage {
            a.usage("received-before-revoke")
        } else {
            a.policy(1)
        };
        transfer(&a, &mut b);
        domains::set_grant(&b.db, &b.auth, "a", domain, false, 8).unwrap();
        let local = if domain == Domain::Usage {
            b.usage("local-after-revoke")
        } else {
            b.policy(2)
        };
        assert!(!local.context.contains_key("a"));
        assert_eq!(
            journal::ready(&b.db, &b.auth, domain, 256).unwrap(),
            vec![local.id.clone()]
        );
        b.restart();
        assert!(journal::apply_builtin(&mut b.db, &b.auth, &local.id).unwrap());
        assert!(matches!(
            journal::apply_builtin(&mut b.db, &b.auth, &revoked.id),
            Err(ReplicaError::Unauthorized)
        ));
        assert_eq!(b.count("replica_applied"), 1);
    }
}

#[test]
fn applied_revoked_history_does_not_block_offline_catch_up_from_live_author() {
    for domain in [Domain::Usage, Domain::Policy] {
        let [mut a, mut b, mut c] = fleet();
        if domain == Domain::Usage {
            a.usage("original");
        } else {
            a.policy(1);
        }
        transfer(&a, &mut b);
        b.apply();
        domains::set_grant(&b.db, &b.auth, "a", domain, false, 8).unwrap();
        let local = if domain == Domain::Usage {
            b.usage("local-after-revoke")
        } else {
            b.policy(2)
        };
        b.apply();
        let page = b.page_for(&c);
        assert_eq!(
            page.operations.iter().map(|op| &op.id).collect::<Vec<_>>(),
            vec![&local.id]
        );
        assert!(!page.more);
        assert_eq!(transfer(&b, &mut c), 1);
        assert_eq!(c.apply(), 1);
        assert_eq!(c.count("replica_ops"), 1);
    }
}

#[test]
fn live_history_from_before_and_after_revocation_reaches_an_offline_nonmember() {
    for domain in [Domain::Usage, Domain::Policy] {
        let [mut a, mut b, mut c] = fleet();
        if domain == Domain::Usage {
            a.usage("original");
        } else {
            a.policy(1);
        }
        transfer(&a, &mut b);
        b.apply();
        let before = if domain == Domain::Usage {
            b.usage("before-revoke")
        } else {
            b.policy(2)
        };
        b.apply();
        c.auth.members.remove("a");
        domains::set_grant(&b.db, &b.auth, "a", domain, false, 8).unwrap();
        let after = if domain == Domain::Usage {
            b.usage("after-revoke")
        } else {
            b.policy(3)
        };
        if domain == Domain::Policy {
            assert_eq!(before.context.get("a"), Some(&1));
        }
        assert_eq!(transfer(&b, &mut c), 2);
        c.restart();
        assert_eq!(c.apply(), 2);
        assert_eq!(journal::pending(&c.db, domain, 256).unwrap().len(), 0);
        if domain == Domain::Usage {
            assert_eq!(c.count("fleet_attempts"), 2);
        } else {
            assert_eq!(
                journal::candidates(&c.db, "fleet", "/accounts/account/weight").unwrap()[0].id,
                after.id
            );
        }
    }
}

#[test]
fn revoked_forwarded_author_is_recorded_without_poisoning_independent_live_op() {
    let [mut a, mut b, mut c] = fleet();
    let live = b.usage("independent-live");
    let rejected = a.usage("revoked-origin");
    transfer(&a, &mut b);
    let stale_page = b.page_for(&c); // Authenticated offers changed after page creation.
    domains::set_grant(&c.db, &c.auth, "a", Domain::Usage, false, 8).unwrap();
    assert_eq!(stale_page.operations.len(), 2);
    assert_eq!(c.receive("b", &stale_page), 1);
    assert!(journal::operation(&c.db, &rejected.id).unwrap().is_none());
    assert!(journal::operation(&c.db, &live.id).unwrap().is_some());
    assert_eq!(c.count("replica_rejected"), 1);
    assert!(
        !journal::frontier(&c.db, Domain::Usage)
            .unwrap()
            .contains_key("a")
    );
    c.restart();
    assert_eq!(c.receive("b", &stale_page), 0);
    assert_eq!(c.apply(), 1);
    assert!(b.page_for(&c).operations.is_empty());
    domains::set_grant(&c.db, &c.auth, "a", Domain::Usage, true, 9).unwrap();
    assert_eq!(transfer(&b, &mut c), 1); // Rejection was not a false accepted receipt.
    assert_eq!(c.apply(), 1);
    assert_eq!(c.count("fleet_attempts"), 2);
}

#[test]
fn negotiated_authors_skip_multiple_pages_of_revoked_history_and_survive_restart() {
    let [mut a, mut b, mut c] = fleet();
    for i in 0..300 {
        a.usage(&format!("revoked-{i}"));
    }
    transfer(&a, &mut b);
    let live = b.usage("last-but-live");
    domains::set_grant(&c.db, &c.auth, "a", Domain::Usage, false, 8).unwrap();
    let handshake =
        exchange::page(&c.db, &c.auth, "b", &BTreeMap::new(), &BTreeMap::new()).unwrap();
    b.receive("c", &handshake);
    b.restart();
    let page = exchange::page(
        &b.db,
        &b.auth,
        "c",
        &journal::peer_frontier(&b.db, "c").unwrap(),
        &journal::peer_authors(&b.db, "c").unwrap(),
    )
    .unwrap();
    assert_eq!(page.operations.len(), 1);
    assert_eq!(page.operations[0].id, live.id);
    assert!(!page.more);
    assert_eq!(c.receive("b", &page), 1);
    assert_eq!(c.apply(), 1);
}

#[test]
fn late_policy_predecessors_do_not_resurrect_or_change_conflict_resolution() {
    let [mut a, mut b, mut c] = fleet();
    let original = a.policy(1);
    transfer(&a, &mut b);
    b.apply();
    b.policy(2);
    b.apply();
    domains::set_grant(&b.db, &b.auth, "a", Domain::Policy, false, 8).unwrap();
    transfer(&b, &mut c);
    c.apply();
    let latest = c.policy(3);
    c.apply();
    assert_eq!(latest.context.get("a"), Some(&original.id.seq));
    transfer(&a, &mut c); // A's payload arrives after B and C's observed descendants.
    c.apply();
    assert_eq!(
        journal::candidates(&c.db, "fleet", "/accounts/account/weight").unwrap()[0].id,
        latest.id
    );
    assert!(journal::policy_conflicts(&c.db).unwrap().is_empty());
    transfer(&c, &mut a);
    a.apply();
    assert_eq!(
        journal::candidates(&a.db, "fleet", "/accounts/account/weight").unwrap(),
        journal::candidates(&c.db, "fleet", "/accounts/account/weight").unwrap()
    );
}

#[test]
fn signature_authenticates_every_operation_field() {
    let [mut a, _, _] = fleet();
    let original = a.usage("original");
    for field in 0..7 {
        let mut forged = original.clone();
        match field {
            0 => forged.id.author = "b".into(),
            1 => forged.id.seq += 1,
            2 => forged.group = "other".into(),
            3 => forged.domain = Domain::Secrets,
            4 => forged.key = "changed".into(),
            5 => forged.payload["record"]["cost_micros"] = json!(99),
            _ => {
                forged.context.insert("b".into(), 1);
            }
        }
        assert!(forged.verify(&a.key.verifying_key()).is_err());
    }
    original.verify(&a.key.verifying_key()).unwrap();
}

fn usage_record(machine: &str) -> noli_gateway::replica::usage::UsageRecord {
    use noli_gateway::{
        ledger::{AttemptStatus, CostKind},
        replica::usage::{Attribution, UsageRecord},
    };
    UsageRecord { http_status: None, failure: None, request_id: "request".into(),
    n: 1,
    created_ms: 0,
    started_ms: 0,
    finished_ms: 10,
    caller: Attribution {
        machine: machine.into(),
        project: None,
        fleet_project: None,
        thread: None,
        task: None,
        component: None,
    },
    account_id: "account".into(),
    account_label: "Work".into(),
    provider: "open_ai".into(),
    model: "model".into(),
    status: AttemptStatus::Succeeded,
    usage: Default::default(),
    accounting: None,
    latency_ms: Some(10),
    ttft_ms: Some(1),
    cost_micros: Some(7),
    cost_partial: false,
    cost_kind: CostKind::ApiEstimate,
    price_card_id: None,
    response_id: None, }
}

// Project metadata catalog (`gateway.usage_projects`).

const SOURCE_HASH: &str = "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef";

/// A real RGBA PNG; `padding` adds an ancillary chunk to inflate its size.
fn png(width: u32, height: u32, padding: usize) -> Vec<u8> {
    use std::io::Write;
    fn chunk(out: &mut Vec<u8>, kind: &[u8; 4], data: &[u8]) {
        out.extend((data.len() as u32).to_be_bytes());
        let mut crc = crc32fast::Hasher::new();
        crc.update(kind);
        crc.update(data);
        out.extend(kind);
        out.extend(data);
        out.extend(crc.finalize().to_be_bytes());
    }
    let mut out = vec![0x89, b'P', b'N', b'G', b'\r', b'\n', 0x1a, b'\n'];
    let mut header = Vec::new();
    header.extend(width.to_be_bytes());
    header.extend(height.to_be_bytes());
    header.extend([8, 6, 0, 0, 0]);
    chunk(&mut out, b"IHDR", &header);
    if padding > 0 {
        let mut text = b"Comment\0".to_vec();
        text.resize(text.len() + padding, b'x');
        chunk(&mut out, b"tEXt", &text);
    }
    let rows: Vec<u8> = (0..height)
        .flat_map(|_| std::iter::once(0).chain(std::iter::repeat_n(0x7f, width as usize * 4)))
        .collect();
    let mut encoder = flate2::write::ZlibEncoder::new(Vec::new(), flate2::Compression::default());
    encoder.write_all(&rows).unwrap();
    chunk(&mut out, b"IDAT", &encoder.finish().unwrap());
    chunk(&mut out, b"IEND", &[]);
    out
}

fn icon(png: &[u8]) -> ProjectIcon {
    use base64::Engine;
    ProjectIcon {
        source_hash: SOURCE_HASH.into(),
        data_url: format!("data:image/png;base64,{}", base64::engine::general_purpose::STANDARD.encode(png)),
    }
}

fn metadata(name: &str) -> ProjectMetadata {
    ProjectMetadata {
        name: name.into(),
        repository_key: Some("git.example/team/noli".into()),
        icon: Some(icon(&png(32, 32, 0))),
    }
}

fn row(origin: &str, project: &str, metadata: &ProjectMetadata) -> (String, String, ProjectMetadata) {
    (origin.into(), project.into(), metadata.clone())
}

impl Node {
    fn publish_projects(&mut self, entries: &[(&str, &ProjectMetadata)]) -> bool {
        let values: Vec<_> = entries.iter().map(|(id, value)| (id.to_string(), (*value).clone())).collect();
        projects::publish(&mut self.db, &self.auth, &self.key, &values, 5).unwrap()
    }

    fn lookup(&self, keys: &[(&str, &str)]) -> Vec<(String, String, ProjectMetadata)> {
        let keys: Vec<_> = keys.iter().map(|(origin, project)| (origin.to_string(), project.to_string())).collect();
        projects::lookup(&self.db, &self.auth, &keys).unwrap()
    }

    /// Usage readers install this singleton; its revision wakes them.
    fn track_usage_revision(&self) {
        self.db
            .execute(
                "INSERT INTO usage_projection_meta(singleton,local_machine) VALUES (1,?1)",
                [&self.auth.local_author],
            )
            .unwrap();
    }

    fn usage_revision(&self) -> i64 {
        self.db
            .query_row("SELECT revision FROM usage_projection_meta WHERE singleton=1", [], |row| row.get(0))
            .unwrap()
    }

    fn projected_seq(&self, origin: &str, project: &str) -> i64 {
        self.db
            .query_row(
                "SELECT seq FROM replica_usage_projects WHERE origin=?1 AND project_id=?2",
                [origin, project],
                |row| row.get(0),
            )
            .unwrap()
    }
}

#[test]
fn project_metadata_validation_rejects_null_malformed_and_oversized_values() {
    assert!(metadata("Noli").validate().is_ok());
    let bare = ProjectMetadata { name: "Noli".into(), repository_key: None, icon: None };
    assert!(bare.validate().is_ok());
    let long_name = "n".repeat(projects::MAX_NAME_BYTES + 1);
    let invalid_names = ["", "   ", "line\nbreak", long_name.as_str()];
    for name in invalid_names {
        assert!(ProjectMetadata { name: name.into(), ..bare.clone() }.validate().is_err(), "{name:?}");
    }
    // Only the existing normalized `host/path` key; never a URL, credential or raw path.
    for key in [
        "",
        "https://git.example/team/noli",
        "token@git.example/team/noli",
        "Git.Example/team/noli",
        "git.example",
        "/home/user/noli",
        "git.example/team/noli/",
        "git.example/team noli",
        format!("git.example/{}", "a".repeat(projects::MAX_REPOSITORY_KEY_BYTES)).as_str(),
    ] {
        let value = ProjectMetadata { repository_key: Some(key.into()), ..bare.clone() };
        assert!(value.validate().is_err(), "{key:?}");
    }
    let valid = icon(&png(32, 32, 0));
    let mut signature = png(32, 32, 0);
    signature[1] = b'X';
    let mut truncated = png(32, 32, 0);
    truncated.truncate(truncated.len() - 12);
    for (label, bad) in [
        ("short hash", ProjectIcon { source_hash: "abc".into(), ..valid.clone() }),
        ("uppercase hash", ProjectIcon { source_hash: SOURCE_HASH.to_uppercase(), ..valid.clone() }),
        ("full-size variant", icon(&png(64, 64, 0))),
        ("not square", icon(&png(32, 16, 0))),
        ("signature", icon(&signature)),
        ("truncated", icon(&truncated)),
        ("not png", ProjectIcon { data_url: valid.data_url.replace("image/png", "image/jpeg"), ..valid.clone() }),
        ("not base64", ProjectIcon { data_url: "data:image/png;base64,***".into(), ..valid.clone() }),
    ] {
        assert!(matches!(bad.validate(), Err(ReplicaError::Invalid)), "{label}");
    }
    let oversized = icon(&png(32, 32, projects::MAX_ICON_DATA_URL_BYTES));
    assert!(matches!(oversized.validate(), Err(ReplicaError::TooLarge)));

    // Null, unknown-field (including a claimed origin) and badly keyed
    // payloads can neither be signed nor journaled.
    let mut a = Node::new("a", 1);
    for (key, payload) in [
        ("project", serde_json::Value::Null),
        ("project", json!({"repository_key": null, "icon": null})),
        ("project", json!({"name": null, "repository_key": null, "icon": null})),
        ("project", json!({"name": "Noli", "repository_key": "https://token@git.example/team/noli", "icon": null})),
        ("project", json!({"name": "Noli", "repository_key": null, "icon": null, "origin": "b"})),
        ("project", json!({"name": "Noli", "repository_key": null, "icon": {"source_hash": SOURCE_HASH, "data_url": oversized.data_url}})),
        ("bad key!", json!({"name": "Noli", "repository_key": null, "icon": null})),
    ] {
        assert!(
            journal::append(&mut a.db, &a.auth, &a.key, Domain::UsageProjects, key.into(), payload.clone(), 1).is_err(),
            "{payload}"
        );
    }
    // A batch with one invalid value writes nothing at all.
    let blank = ProjectMetadata { name: " ".into(), ..bare.clone() };
    let changes = a.db.total_changes();
    let batch = vec![("ok".to_string(), bare.clone()), ("blank".to_string(), blank)];
    assert!(matches!(projects::publish(&mut a.db, &a.auth, &a.key, &batch, 5), Err(ReplicaError::Invalid)));
    let duplicate = vec![("same".to_string(), bare.clone()), ("same".to_string(), bare)];
    assert!(matches!(projects::publish(&mut a.db, &a.auth, &a.key, &duplicate, 5), Err(ReplicaError::Invalid)));
    assert_eq!(a.db.total_changes(), changes);
    assert_eq!(a.count("replica_ops"), 0);
}

#[test]
fn project_metadata_publish_projects_locally_and_unchanged_values_write_nothing() {
    let [mut a, _, _] = fleet();
    a.track_usage_revision();
    let noli = metadata("Noli");
    let other = ProjectMetadata { name: "Other".into(), repository_key: None, icon: None };
    assert!(a.publish_projects(&[("p1", &noli), ("p2", &other)]));
    assert_eq!(a.count("replica_ops"), 2);
    assert_eq!(a.count("replica_applied"), 2);
    assert_eq!(a.count("replica_usage_projects"), 2);
    assert!(journal::pending(&a.db, Domain::UsageProjects, 256).unwrap().is_empty());
    assert_eq!(a.usage_revision(), 1, "one wake per publish");
    // Its own causal chain: no usage frontier, own predecessor only.
    assert!(journal::frontier(&a.db, Domain::Usage).unwrap().is_empty());
    let second = journal::operation(&a.db, &OpId { author: "a".into(), seq: 2 }).unwrap().unwrap();
    assert_eq!(second.context, BTreeMap::from([("a".to_string(), 1)]));

    let changes = a.db.total_changes();
    assert!(!a.publish_projects(&[("p1", &noli), ("p2", &other)]));
    assert_eq!(a.db.total_changes(), changes, "unchanged metadata performs no write");
    assert_eq!(a.usage_revision(), 1);

    let renamed = ProjectMetadata { name: "Noli Mobile".into(), ..noli.clone() };
    assert!(a.publish_projects(&[("p1", &renamed), ("p2", &other)]));
    assert_eq!(a.count("replica_ops"), 3, "only the changed project is appended");
    assert_eq!(a.usage_revision(), 2);
    assert_eq!(a.projected_seq("a", "p1"), 3);
    assert_eq!(
        a.lookup(&[("a", "p1"), ("a", "p2"), ("a", "p1"), ("a", "unknown"), ("a", "bad id!"), ("zz", "p1")]),
        vec![row("a", "p1", &renamed), row("a", "p2", &other)]
    );
    let keys: Vec<_> = (0..=projects::MAX_LOOKUP_KEYS).map(|n| ("a".to_string(), format!("p{n}"))).collect();
    assert!(matches!(projects::lookup(&a.db, &a.auth, &keys), Err(ReplicaError::TooLarge)));

    // A different signer can never publish as this origin.
    let foreign = SigningKey::from_bytes(&[9; 32]);
    let value = vec![("p3".to_string(), other.clone())];
    assert!(matches!(projects::publish(&mut a.db, &a.auth, &foreign, &value, 5), Err(ReplicaError::Signature)));
    // The unpaired policy editor's solo group is not a fleet.
    let mut solo = a.auth.clone();
    solo.group = "solo.a".into();
    assert!(!projects::publish(&mut a.db, &solo, &a.key, &value, 5).unwrap());
    assert_eq!(a.count("replica_ops"), 3);
    // Joining another group republishes into that group's chain once, without
    // a usage wake because the displayed metadata did not change.
    a.auth.group = "fleet-2".into();
    assert!(a.publish_projects(&[("p2", &other)]));
    assert!(!a.publish_projects(&[("p2", &other)]));
    assert_eq!(a.count("replica_ops"), 4);
    assert_eq!(a.usage_revision(), 2);
}

#[test]
fn project_metadata_same_project_id_across_authors_stays_distinct() {
    let [mut a, mut b, mut c] = fleet();
    let alpha = metadata("Alpha");
    let beta = ProjectMetadata { name: "Beta".into(), repository_key: Some("git.example/team/beta".into()), icon: None };
    assert!(a.publish_projects(&[("shared", &alpha)]));
    assert!(b.publish_projects(&[("shared", &beta)]));
    transfer(&a, &mut c);
    transfer(&b, &mut c);
    assert_eq!(c.apply(), 2);
    assert_eq!(c.lookup(&[("a", "shared"), ("b", "shared")]), vec![row("a", "shared", &alpha), row("b", "shared", &beta)]);
    // Relayed copies keep the signing author as their origin.
    transfer(&c, &mut a);
    a.apply();
    assert_eq!(a.lookup(&[("a", "shared"), ("b", "shared")]), vec![row("a", "shared", &alpha), row("b", "shared", &beta)]);
    assert_eq!(a.count("replica_usage_projects"), 2);
}

#[test]
fn project_metadata_rejects_foreign_author_spoofing() {
    let [mut a, mut b, mut c] = fleet();
    let alpha = metadata("Alpha");
    assert!(a.publish_projects(&[("project", &alpha)]));
    let genuine = journal::operation(&a.db, &OpId { author: "a".into(), seq: 1 }).unwrap().unwrap();
    let envelope = |operation: Operation| Envelope {
        protocol: exchange::PROTOCOL,
        group: "fleet".into(),
        sender: "b".into(),
        frontier: BTreeMap::new(),
        authors: BTreeMap::new(),
        operations: vec![operation],
        more: false,
    };
    // B claims A's identity but can only sign with its own key.
    let mut forged = genuine.clone();
    forged.payload = json!({"name": "Evil", "repository_key": null, "icon": null});
    forged.sign(&b.key).unwrap();
    assert!(matches!(journal::receive(&mut c.db, &c.auth, "b", &envelope(forged), 2), Err(ReplicaError::Signature)));
    // A relay cannot rewrite A's signed payload either.
    let mut tampered = genuine.clone();
    tampered.payload["name"] = json!("Evil");
    assert!(matches!(journal::receive(&mut c.db, &c.auth, "b", &envelope(tampered), 2), Err(ReplicaError::Signature)));
    // Nor can a payload name another origin: there is no such field.
    let mut claimed = Operation {
        id: OpId { author: "b".into(), seq: 1 },
        payload: json!({"origin": "a", "name": "Evil", "repository_key": null, "icon": null}),
        context: BTreeMap::new(),
        signature: String::new(),
        ..genuine.clone()
    };
    assert!(claimed.sign(&b.key).is_err());
    assert!(c.lookup(&[("a", "project")]).is_empty());
    // The genuine operation relayed by B is attributed to A only.
    transfer(&a, &mut b);
    b.apply();
    transfer(&b, &mut c);
    c.apply();
    assert_eq!(c.lookup(&[("a", "project"), ("b", "project")]), vec![row("a", "project", &alpha)]);
}

#[test]
fn project_metadata_inherits_usage_grant_and_hides_revoked_origins() {
    let [mut a, _, mut c] = fleet();
    c.track_usage_revision();
    assert!(domains::has_grant(&c.db, "a", Domain::UsageProjects).unwrap());
    // No independent permission: it can't be granted or withheld on its own.
    assert!(matches!(
        domains::set_grant(&c.db, &c.auth, "a", Domain::UsageProjects, false, 3),
        Err(ReplicaError::Invalid)
    ));
    let grants: i64 = c
        .db
        .query_row("SELECT COUNT(*) FROM replica_domain_grants WHERE domain='gateway.usage_projects'", [], |row| row.get(0))
        .unwrap();
    assert_eq!(grants, 0);
    let alpha = metadata("Alpha");
    assert!(a.publish_projects(&[("project", &alpha)]));
    transfer(&a, &mut c);
    assert_eq!(c.apply(), 1);
    assert_eq!(c.usage_revision(), 1, "applied metadata wakes usage readers");
    assert_eq!(c.lookup(&[("a", "project")]), vec![row("a", "project", &alpha)]);

    domains::set_grant(&c.db, &c.auth, "a", Domain::Usage, false, 3).unwrap();
    assert!(!domains::has_grant(&c.db, "a", Domain::UsageProjects).unwrap());
    assert!(!exchange::author_offers(&c.db, &c.auth, "a").unwrap().contains_key(&Domain::UsageProjects));
    // B is no longer offered A's catalog or usage relayed through C.
    assert!(!exchange::author_offers(&c.db, &c.auth, "b").unwrap()[&Domain::UsageProjects].contains("a"));
    // Retained for history, hidden while the origin is not authorized.
    assert!(c.lookup(&[("a", "project")]).is_empty());
    assert_eq!(c.count("replica_usage_projects"), 1);
    let beta = metadata("Beta");
    assert!(a.publish_projects(&[("project", &beta)]));
    let update = journal::operation(&a.db, &OpId { author: "a".into(), seq: 2 }).unwrap().unwrap();
    let forced = Envelope {
        protocol: exchange::PROTOCOL,
        group: "fleet".into(),
        sender: "a".into(),
        frontier: BTreeMap::new(),
        authors: BTreeMap::new(),
        operations: vec![update],
        more: false,
    };
    assert!(matches!(journal::receive(&mut c.db, &c.auth, "a", &forced, 4), Err(ReplicaError::Unauthorized)));
    assert!(a.page_for(&c).operations.is_empty(), "C no longer offers A's chain");
    // This machine's own projects are always visible.
    let gamma = metadata("Gamma");
    assert!(c.publish_projects(&[("own", &gamma)]));
    assert_eq!(c.lookup(&[("a", "project"), ("c", "own")]), vec![row("c", "own", &gamma)]);
    // Reauthorizing Usage restores retained metadata and catches up.
    domains::set_grant(&c.db, &c.auth, "a", Domain::Usage, true, 5).unwrap();
    assert_eq!(c.lookup(&[("a", "project")]), vec![row("a", "project", &alpha)]);
    transfer(&a, &mut c);
    assert_eq!(c.apply(), 1);
    assert_eq!(c.lookup(&[("a", "project")]), vec![row("a", "project", &beta)]);
}

#[test]
fn project_metadata_receive_and_apply_are_noop_free_and_ignore_older_records() {
    let [mut a, mut b, _] = fleet();
    b.track_usage_revision();
    let alpha = metadata("Alpha");
    let beta = metadata("Beta");
    assert!(a.publish_projects(&[("project", &alpha)]));
    assert!(a.publish_projects(&[("project", &beta)]));
    let page = a.page_for(&b);
    assert_eq!(b.receive("a", &page), 2);
    let ids = journal::ready(&b.db, &b.auth, Domain::UsageProjects, 256).unwrap();
    assert_eq!(ids.len(), 2);
    // Newest first, then the older record: its receipt commits, the projection does not move.
    assert!(journal::apply_builtin(&mut b.db, &b.auth, &ids[1]).unwrap());
    assert_eq!(b.usage_revision(), 1);
    assert!(journal::apply_builtin(&mut b.db, &b.auth, &ids[0]).unwrap());
    assert_eq!(b.usage_revision(), 1);
    assert_eq!(b.projected_seq("a", "project"), 2);
    assert_eq!(b.lookup(&[("a", "project")]), vec![row("a", "project", &beta)]);
    // Receiving and applying nothing new writes nothing.
    let changes = b.db.total_changes();
    assert_eq!(b.receive("a", &page), 0);
    assert_eq!(b.apply(), 0);
    assert!(!journal::apply_builtin(&mut b.db, &b.auth, &ids[1]).unwrap());
    assert_eq!(b.db.total_changes(), changes);
    assert_eq!(b.usage_revision(), 1);
}
