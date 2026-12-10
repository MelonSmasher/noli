#![allow(clippy::unwrap_used, clippy::expect_used)]
use ed25519_dalek::SigningKey;
use noli_gateway::{
    ledger::store::GatewayStore,
    policy::{self, RoutingPolicy, ScheduleMode, replicate, settings},
    replica::{Authority, DesiredValue, Domain, Envelope, Member, domains, exchange, journal},
};
use serde_json::json;
use std::{collections::BTreeMap, sync::Arc};
struct Node {
    store: Arc<GatewayStore>,
    signer: SigningKey,
    authority: Authority,
    _dir: tempfile::TempDir,
}
impl Node {
    fn new(id: &str, seed: u8) -> Self {
        let dir = tempfile::tempdir().unwrap();
        let signer = SigningKey::from_bytes(&[seed; 32]);
        let authority = Authority {
            group: "fleet".into(),
            local_author: id.into(),
            local_key: signer.verifying_key(),
            members: BTreeMap::new(),
        };
        Self {
            store: Arc::new(GatewayStore::open(dir.path()).unwrap()),
            signer,
            authority,
            _dir: dir,
        }
    }
    fn trust(&mut self, other: &Self) {
        self.authority.members.insert(
            other.authority.local_author.clone(),
            Member {
                transport: other.authority.local_author.clone(),
                author: other.authority.local_author.clone(),
                key: other.authority.local_key,
            },
        );
        let authority = self.authority.clone();
        let peer = other.authority.local_author.clone();
        self.store
            .write_blocking(move |db| {
                domains::offer_defaults(db, &authority, 1).unwrap();
                // Paired machines exchange offers before signing: a journal
                // that has heard from no member signs nothing
                // (`journal::signing_paused`).
                let authors = exchange::author_offers(db, &authority, &peer).unwrap();
                let offer = Envelope {
                    protocol: exchange::PROTOCOL,
                    group: authority.group.clone(),
                    sender: peer.clone(),
                    frontier: authors.keys().map(|domain| (*domain, BTreeMap::new())).collect(),
                    authors,
                    operations: Vec::new(),
                    more: false,
                };
                journal::receive(db, &authority, &peer, &offer, 1).unwrap();
                Ok(())
            })
            .unwrap();
    }
    fn set(&self, profile: &str, field: &str, value: DesiredValue) {
        let authority = self.authority.clone();
        let signer = self.signer.clone();
        let profile = profile.to_owned();
        let field = field.to_owned();
        self.store
            .write_blocking(move |db| {
                replicate::append(db, &authority, &signer, profile, field, value, 1).unwrap();
                Ok(())
            })
            .unwrap();
    }
    fn policy(&self) -> RoutingPolicy {
        let id = self.authority.local_author.clone();
        self.store
            .write_blocking(move |db| Ok(settings::snapshot(db, &id)?.policy))
            .unwrap()
    }
    fn send(&self, to: &Self) {
        let authority = to.authority.clone();
        let from = self.authority.local_author.clone();
        let page_authority = self.authority.clone();
        let peer = to.authority.local_author.clone();
        let known = to
            .store
            .write_blocking(|db| Ok(journal::frontiers(db).unwrap()))
            .unwrap();
        let accepted: std::collections::BTreeSet<String> = to
            .authority
            .members
            .values()
            .map(|member| member.author.clone())
            .chain(std::iter::once(to.authority.local_author.clone()))
            .collect();
        let accepted = Domain::ALL
            .into_iter()
            .map(|domain| (domain, accepted.clone()))
            .collect();
        let page = self
            .store
            .write_blocking(move |db| {
                Ok(exchange::page(db, &page_authority, &peer, &known, &accepted).unwrap())
            })
            .unwrap();
        to.store
            .write_blocking(move |db| {
                journal::receive(db, &authority, &from, &page, 1).unwrap();
                for id in journal::ready(db, &authority, Domain::Policy, 256).unwrap() {
                    let op = journal::operation(db, &id).unwrap().unwrap();
                    replicate::validate_operation(&op).unwrap();
                    journal::apply_builtin(db, &authority, &id).unwrap();
                }
                settings::materialize(db, &authority.local_author, false)?;
                Ok(())
            })
            .unwrap();
    }
}

#[test]
fn legacy_policy_defaults_auto_and_rejects_disabling_auto_or_unknown_defaults() {
    let mut legacy = serde_json::to_value(RoutingPolicy::default()).unwrap();
    legacy.as_object_mut().unwrap().remove("default_effort");
    legacy.as_object_mut().unwrap().remove("favorite_models");
    let legacy: RoutingPolicy = serde_json::from_value(legacy).unwrap();
    assert_eq!(legacy.default_effort, "auto");
    assert!(legacy.favorite_models.is_empty());
    for effort in std::iter::once("auto").chain(noli_gateway::Effort::ALL.iter().map(|effort| effort.as_str())) {
        assert!(settings::validate_edit("fleet", "/default_effort", &DesiredValue::Set(json!(effort))).is_ok());
    }
    for effort in ["off", "inherit", "AUTO", "unknown", ""] {
        assert!(settings::validate_edit("fleet", "/default_effort", &DesiredValue::Set(json!(effort))).is_err());
    }
    let mut rule = serde_json::to_value(policy::ModelRule::default()).unwrap();
    rule["disabled_efforts"] = json!(["auto"]);
    assert!(settings::validate_edit("fleet", "/models/*", &DesiredValue::Set(rule)).is_err());
    let mut legacy_rule = serde_json::to_value(policy::ModelRule::default()).unwrap();
    legacy_rule.as_object_mut().unwrap().remove("disabled_efforts");
    assert!(serde_json::from_value::<policy::ModelRule>(legacy_rule).unwrap().disabled_efforts.is_empty());
    let node = Node::new("default-validation", 9);
    let mut invalid = node.store.policy().unwrap();
    invalid.policy.default_effort = "off".into();
    assert!(node.store.set_policy(invalid.revision, invalid.policy).is_err());
}

#[test]
fn signed_effort_defaults_and_whole_rules_sync_and_reset_without_losing_fleet_values() {
    let mut a = Node::new("a", 1);
    let mut b = Node::new("b", 2);
    a.trust(&b);
    b.trust(&a);
    let rule = |effort| serde_json::to_value(policy::ModelRule {
        disabled_efforts: [effort].into(), ..Default::default()
    }).unwrap();
    a.set("fleet", "/default_effort", DesiredValue::Set(json!("high")));
    a.set("fleet", "/models/openai~1*", DesiredValue::Set(rule(noli_gateway::Effort::High)));
    a.send(&b);
    assert_eq!(a.policy(), b.policy());
    a.set("machine:a", "/default_effort", DesiredValue::Set(json!("low")));
    a.set("machine:a", "/models/openai~1*", DesiredValue::Set(rule(noli_gateway::Effort::Low)));
    a.send(&b);
    let pattern = policy::ModelPattern::new("openai/*");
    assert_eq!(a.policy().default_effort, "low");
    assert_eq!(a.policy().models[&pattern].disabled_efforts, [noli_gateway::Effort::Low].into());
    assert_eq!(b.policy().default_effort, "high");
    assert_eq!(b.policy().models[&pattern].disabled_efforts, [noli_gateway::Effort::High].into());
    a.set("machine:a", "/default_effort", DesiredValue::Default);
    a.set("machine:a", "/models/openai~1*", DesiredValue::Default);
    assert_eq!(a.policy().default_effort, "auto");
    assert!(a.policy().models[&pattern].disabled_efforts.is_empty());
    a.set("machine:a", "/default_effort", DesiredValue::Inherit);
    a.set("machine:a", "/models/openai~1*", DesiredValue::Inherit);
    a.send(&b);
    assert_eq!(a.policy(), b.policy());
    assert_eq!(a.policy().default_effort, "high");
    assert_eq!(a.policy().models[&pattern].disabled_efforts, [noli_gateway::Effort::High].into());
}

#[test]
fn signed_favorites_sync_machine_false_and_default_then_inherit_future_fleet_edits() {
    let mut a = Node::new("a", 1);
    let mut b = Node::new("b", 2);
    a.trust(&b);
    b.trust(&a);
    let selector = "work/vendor~model";
    let field = "/favorite_models/work~1vendor~0model";
    a.set("fleet", field, DesiredValue::Set(json!(true)));
    a.send(&b);
    assert_eq!(a.policy(), b.policy());
    assert_eq!(b.policy().favorite_models.get(selector), Some(&true));
    let author_key = a.signer.verifying_key();
    b.store.write_blocking(move |db| {
        let heads = journal::candidates(db, "fleet", field).unwrap();
        assert_eq!(heads.len(), 1);
        assert_eq!(heads[0].key, field);
        heads[0].verify(&author_key).unwrap();
        assert_eq!(journal::operation(db, &heads[0].id).unwrap(), Some(heads[0].clone()));
        Ok(())
    }).unwrap();
    a.set("machine:a", field, DesiredValue::Set(json!(false)));
    a.send(&b);
    assert_eq!(a.policy().favorite_models.get(selector), Some(&false));
    assert_eq!(b.policy().favorite_models.get(selector), Some(&true));
    a.set("machine:a", field, DesiredValue::Default);
    assert_eq!(a.policy().favorite_models.get(selector), Some(&false));
    a.set("machine:a", field, DesiredValue::Inherit);
    a.send(&b);
    assert_eq!(a.policy(), b.policy());
    b.set("fleet", field, DesiredValue::Set(json!(false)));
    b.send(&a);
    assert_eq!(a.policy().favorite_models.get(selector), Some(&false));
    b.set("fleet", field, DesiredValue::Set(json!(true)));
    b.send(&a);
    assert_eq!(a.policy().favorite_models.get(selector), Some(&true));
    assert_eq!(a.policy(), b.policy());
    assert_eq!(a.policy().schedule, RoutingPolicy::default().schedule);
    assert!(a.policy().models.is_empty());
    assert!(a.policy().roles.is_empty());
    a.store.write_blocking(|db| {
        let snapshot = settings::snapshot(db, "a")?;
        assert!(snapshot.overrides.is_empty());
        assert!(snapshot.conflicts.is_empty());
        Ok(())
    }).unwrap();
}

#[test]
fn concurrent_favorites_merge_per_selector_and_reject_nonexact_fields_and_values() {
    let mut a = Node::new("a", 1);
    let mut b = Node::new("b", 2);
    a.trust(&b);
    b.trust(&a);
    a.set("fleet", "/favorite_models/first", DesiredValue::Set(json!(true)));
    b.set("fleet", "/favorite_models/second", DesiredValue::Set(json!(true)));
    a.send(&b);
    b.send(&a);
    assert_eq!(a.policy(), b.policy());
    assert_eq!(a.policy().favorite_models, [("first".into(), true), ("second".into(), true)].into());
    a.set("fleet", "/favorite_models/first", DesiredValue::Default);
    b.set("fleet", "/favorite_models/second", DesiredValue::Set(json!(false)));
    a.send(&b);
    b.send(&a);
    assert_eq!(a.policy(), b.policy());
    assert_eq!(a.policy().favorite_models, [("first".into(), false), ("second".into(), false)].into());
    a.store.write_blocking(|db| {
        assert!(journal::policy_conflicts(db).unwrap().is_empty());
        Ok(())
    }).unwrap();
    assert_eq!(settings::canonical_field("favorite_models/work~1vendor~0model").unwrap(),
        "/favorite_models/work~1vendor~0model");
    for field in ["/favorite_models", "/favorite_models/", "/favorite_models/*", "/favorite_models/provider~1*",
        "/favorite_models/invalid selector", "/favorite_models/~1leading", "/favorite_models/trailing~1",
        "/favorite_models/provider/model", "/favorite_models/first/unknown", "/unknown_favorites/first"] {
        for desired in [DesiredValue::Set(json!(true)), DesiredValue::Default, DesiredValue::Inherit] {
            assert!(settings::validate_edit("fleet", field, &desired).is_err(), "{field}");
        }
    }
    for value in [json!(null), json!(1), json!("true"), json!([]), json!({})] {
        assert!(settings::validate_edit("fleet", "/favorite_models/first", &DesiredValue::Set(value)).is_err());
    }
    // Discovery is machine-local: signed exact preferences can remain dormant.
    assert!(settings::validate_edit("fleet", "/favorite_models/provider~1future", &DesiredValue::Set(json!(true))).is_ok());
    let mut invalid = RoutingPolicy::default();
    invalid.favorite_models.insert("provider/*".into(), true);
    assert!(settings::validate(&invalid).is_err());
}
#[test]
fn signed_field_updates_converge_with_machine_overrides_and_default_inherit() {
    let mut a = Node::new("a", 1);
    let mut b = Node::new("b", 2);
    a.trust(&b);
    b.trust(&a);
    a.set("fleet", "/schedule", DesiredValue::Set(json!("take_turns")));
    a.send(&b);
    assert_eq!(a.policy(), b.policy());
    a.set(
        "machine:a",
        "/schedule",
        DesiredValue::Set(json!("fastest")),
    );
    a.send(&b);
    assert_eq!(a.policy().schedule, ScheduleMode::Fastest);
    assert_eq!(b.policy().schedule, ScheduleMode::TakeTurns);
    a.set("machine:a", "/schedule", DesiredValue::Default);
    assert_eq!(a.policy().schedule, ScheduleMode::ExpiringSoonest);
    a.set("machine:a", "/schedule", DesiredValue::Inherit);
    assert_eq!(a.policy().schedule, ScheduleMode::TakeTurns);
}
#[test]
fn concurrent_fields_do_not_lose_independent_edits_and_same_field_surfaces_conflict() {
    let mut a = Node::new("a", 1);
    let mut b = Node::new("b", 2);
    a.trust(&b);
    b.trust(&a);
    a.set("fleet", "/schedule", DesiredValue::Set(json!("fastest")));
    b.set(
        "fleet",
        "/keep_conversations_together",
        DesiredValue::Set(json!(false)),
    );
    a.send(&b);
    b.send(&a);
    assert_eq!(a.policy(), b.policy());
    assert_eq!(a.policy().schedule, ScheduleMode::Fastest);
    assert!(!a.policy().keep_conversations_together);
    a.set(
        "fleet",
        "/schedule",
        DesiredValue::Set(json!("lowest_cost")),
    );
    b.set("fleet", "/schedule", DesiredValue::Set(json!("your_order")));
    a.send(&b);
    b.send(&a);
    assert_eq!(a.policy().schedule, ScheduleMode::ExpiringSoonest);
    let conflicts = a
        .store
        .write_blocking(|db| Ok(journal::policy_conflicts(db).unwrap()))
        .unwrap();
    assert_eq!(conflicts.len(), 1);
    assert_eq!(conflicts[0].candidates.len(), 2);
    a.set("fleet", "/schedule", DesiredValue::Set(json!("your_order")));
    a.send(&b);
    assert_eq!(a.policy(), b.policy());
    assert_eq!(a.policy().schedule, ScheduleMode::YourOrder);
}
#[test]
fn field_paths_reject_machine_network_in_fleet_and_bad_caps() {
    for field in ["/accounts/a/proxy", "/accounts/a/headers"] {
        assert!(settings::validate_edit("fleet", field, &DesiredValue::Default).is_err());
    }
    assert!(
        settings::validate_edit(
            "fleet",
            "/accounts/a/max_concurrent",
            &DesiredValue::Set(json!(0))
        )
        .is_err()
    );
    assert!(
        settings::validate_edit("fleet", "/accounts/a/weight", &DesiredValue::Set(json!(0)))
            .is_err()
    );
    assert!(
        settings::validate_edit(
            "machine:a",
            "/accounts/a/proxy",
            &DesiredValue::Set(json!({"kind":"url","url":"http://127.0.0.1:8080"}))
        )
        .is_ok()
    );
    assert!(
        settings::validate_edit(
            "machine:a",
            "/accounts/a/headers",
            &DesiredValue::Set(json!({"authorization":"not-a-credential"}))
        )
        .is_err()
    );
    let mut rule = policy::ModelRule::default();
    rule.payload_overrides
        .insert("endpoint".into(), json!("http://192.168.1.2:8080"));
    assert!(
        settings::validate_edit(
            "fleet",
            "/models/model",
            &DesiredValue::Set(serde_json::to_value(rule).unwrap())
        )
        .is_err()
    );
    assert_eq!(
        settings::canonical_field("/models/openai~1model").unwrap(),
        "/models/openai~1model"
    );
}
#[test]
fn dry_run_has_exact_override_precedence_and_does_not_write() {
    let node = Node::new("a", 1);
    node.set("fleet", "/schedule", DesiredValue::Set(json!("fastest")));
    node.set(
        "machine:a",
        "/schedule",
        DesiredValue::Set(json!("your_order")),
    );
    let before = node.store.policy().unwrap();
    let result = node
        .store
        .write_blocking(|db| {
            settings::snapshot_edit(
                db,
                "a",
                Some(("fleet", "/schedule", &DesiredValue::Set(json!("balanced")))),
            )
        })
        .unwrap();
    assert_eq!(result.policy.schedule, ScheduleMode::YourOrder);
    assert_eq!(node.store.policy().unwrap(), before);
    let result = node
        .store
        .write_blocking(|db| {
            settings::snapshot_edit(
                db,
                "a",
                Some(("machine:a", "/schedule", &DesiredValue::Inherit)),
            )
        })
        .unwrap();
    assert_eq!(result.policy.schedule, ScheduleMode::Fastest);
}
#[test]
fn invalid_journal_projection_rolls_back_signed_op_and_revision() {
    let node = Node::new("a", 1);
    let authority = node.authority.clone();
    let signer = node.signer.clone();
    let before = node.store.policy().unwrap();
    node.store
        .write_blocking(move |db| {
            let result = journal::append_with(
                db,
                &authority,
                &signer,
                Domain::Policy,
                "/schedule".into(),
                json!({"profile":"fleet","desired":{"mode":"set","value":"fastest"}}),
                1,
                |_, _| Err(noli_gateway::replica::ReplicaError::Invalid),
            );
            assert!(result.is_err());
            assert_eq!(journal::frontier(db, Domain::Policy).unwrap().len(), 0);
            Ok(())
        })
        .unwrap();
    assert_eq!(node.store.policy().unwrap(), before);
}

#[test]
fn three_nodes_preserve_visible_conflicts_through_partition_restart_and_resolution() {
    let mut a = Node::new("a", 1);
    let mut b = Node::new("b", 2);
    let mut c = Node::new("c", 3);
    a.trust(&b);
    a.trust(&c);
    b.trust(&a);
    b.trust(&c);
    c.trust(&a);
    c.trust(&b);
    a.set("fleet", "/schedule", DesiredValue::Set(json!("fastest")));
    b.set("fleet", "/schedule", DesiredValue::Set(json!("take_turns")));
    a.send(&b);
    b.send(&a);
    b.send(&c);
    let conflicts = |node: &Node| {
        node.store
            .write_blocking(|db| Ok(journal::policy_conflicts(db).unwrap()))
            .unwrap()
    };
    assert_eq!(conflicts(&a), conflicts(&b));
    assert_eq!(conflicts(&b), conflicts(&c));
    assert_eq!(conflicts(&c)[0].candidates.len(), 2);
    assert_eq!(c.policy().schedule, ScheduleMode::ExpiringSoonest);
    let dir = c._dir.path().to_owned();
    drop(c.store);
    c.store = Arc::new(GatewayStore::open(dir).unwrap());
    assert_eq!(conflicts(&a), conflicts(&c));
    c.set("fleet", "/schedule", DesiredValue::Set(json!("fastest")));
    c.send(&a);
    a.send(&b);
    for node in [&a, &b, &c] {
        assert!(conflicts(node).is_empty());
        assert_eq!(node.policy().schedule, ScheduleMode::Fastest);
    }
}

#[test]
fn secret_or_unknown_policy_fields_are_rejected_before_journal_persistence() {
    let node = Node::new("a", 1);
    let authority = node.authority.clone();
    let signer = node.signer.clone();
    node.store
        .write_blocking(move |db| {
            for (field, value) in [
                (
                    "/accounts/account/headers",
                    json!({"authorization":"sentinel"}),
                ),
                (
                    "/roles/title",
                    json!({"primary":"model","effort":null,"fallbacks":[],"credential":"sentinel"}),
                ),
            ] {
                let result = journal::append(
                    db,
                    &authority,
                    &signer,
                    Domain::Policy,
                    field.into(),
                    json!({"profile":"machine:a","desired":{"mode":"set","value":value}}),
                    1,
                );
                assert!(result.is_err());
            }
            assert!(journal::frontier(db, Domain::Policy).unwrap().is_empty());
            Ok(())
        })
        .unwrap();
}

#[test]
fn default_suggestion_seeds_only_empty_unconfigured_policy() {
    let node = Node::new("a", 1);
    let seed = |model: &str| {
        let authority = node.authority.clone();
        let signer = node.signer.clone();
        let model = policy::ModelRef::new(model);
        node.store
            .write_blocking(move |db| {
                Ok(replicate::seed_default(db, &authority, &signer, model, 1).unwrap())
            })
            .unwrap()
    };
    assert!(seed("first-ready"));
    assert!(!seed("other-ready"));
    assert_eq!(
        node.policy().roles[&policy::RoleName::new("default")]
            .primary
            .as_str(),
        "first-ready"
    );
    node.set("fleet", "/roles/default", DesiredValue::Default);
    assert!(!seed("do-not-restore-explicit-reset"));
    let other = Node::new("b", 2);
    other.set(
        "fleet",
        "/roles/title",
        DesiredValue::Set(json!({"primary":"imported","effort":null,"fallbacks":[]})),
    );
    let authority = other.authority.clone();
    let signer = other.signer.clone();
    assert!(
        !other
            .store
            .write_blocking(move |db| Ok(replicate::seed_default(
                db,
                &authority,
                &signer,
                policy::ModelRef::new("unwanted"),
                1
            )
            .unwrap()))
            .unwrap()
    );
}

#[test]
fn foreign_machine_role_does_not_block_local_default_seed() {
    let node = Node::new("local", 1);
    node.set(
        "machine:other",
        "/roles/title",
        DesiredValue::Set(json!({"primary":"other-model","effort":null,"fallbacks":[]})),
    );
    assert!(node.policy().roles.is_empty());
    let authority = node.authority.clone();
    let signer = node.signer.clone();
    assert!(
        node.store
            .write_blocking(move |db| Ok(replicate::seed_default(
                db,
                &authority,
                &signer,
                policy::ModelRef::new("local-ready"),
                2
            )
            .unwrap()))
            .unwrap()
    );
    assert_eq!(
        node.policy().roles[&policy::RoleName::new("default")]
            .primary
            .as_str(),
        "local-ready"
    );
}

#[test]
fn machine_lan_payload_never_enters_signed_replication_journal() {
    let mut node = Node::new("local", 1);
    let mut peer = Node::new("peer", 2);
    node.trust(&peer);
    peer.trust(&node);
    let authority = node.authority.clone();
    let signer = node.signer.clone();
    node.store
        .write_blocking(move |db| {
            for endpoint in [
                "http://192.168.1.2:8080",
                "http://localhost:8080",
                "http://[fd00::1]:8080",
                "http://gateway.local",
            ] {
                let mut rule = policy::ModelRule::default();
                rule.payload_overrides
                    .insert("endpoint".into(), json!(endpoint));
                let desired = DesiredValue::Set(serde_json::to_value(rule).unwrap());
                assert!(settings::validate_edit("fleet", "/models/model", &desired).is_err());
                assert!(
                    settings::validate_edit("machine:local", "/models/model", &desired).is_ok()
                );
                assert!(
                    replicate::append(
                        db,
                        &authority,
                        &signer,
                        "machine:local".into(),
                        "/models/model".into(),
                        desired.clone(),
                        1
                    )
                    .is_err()
                );
                assert!(
                    journal::append(
                        db,
                        &authority,
                        &signer,
                        Domain::Policy,
                        "/models/model".into(),
                        serde_json::to_value(noli_gateway::replica::PolicyValue {
                            profile: "machine:local".into(),
                            desired
                        })
                        .unwrap(),
                        1
                    )
                    .is_err()
                );
            }
            assert!(journal::frontier(db, Domain::Policy).unwrap().is_empty());
            let known = BTreeMap::from([(Domain::Policy, BTreeMap::new())]);
            let accepted = BTreeMap::from([(
                Domain::Policy,
                ["local".into(), "peer".into()].into_iter().collect(),
            )]);
            assert!(
                exchange::page(db, &authority, "peer", &known, &accepted)
                    .unwrap()
                    .operations
                    .is_empty()
            );
            Ok(())
        })
        .unwrap();
}

#[test]
fn solo_multiple_fields_promote_without_solo_causal_dependencies() {
    let mut node = Node::new("local", 1);
    let mut peer = Node::new("peer", 2);
    node.trust(&peer);
    peer.trust(&node);
    let authority = node.authority.clone();
    let signer = node.signer.clone();
    node.store
        .write_blocking(move |db| {
            let mut solo = authority.clone();
            solo.group = replicate::solo_group("local");
            replicate::append(
                db,
                &solo,
                &signer,
                "fleet".into(),
                "/schedule".into(),
                DesiredValue::Set(json!("take_turns")),
                1,
            )
            .unwrap();
            replicate::append(
                db,
                &solo,
                &signer,
                "machine:local".into(),
                "/keep_conversations_together".into(),
                DesiredValue::Set(json!(false)),
                2,
            )
            .unwrap();
            replicate::promote(db, &authority, &signer, 3).unwrap();
            let known = BTreeMap::from([(Domain::Policy, BTreeMap::new())]);
            let accepted = BTreeMap::from([(
                Domain::Policy,
                ["local".into(), "peer".into()].into_iter().collect(),
            )]);
            let page = exchange::page(db, &authority, "peer", &known, &accepted).unwrap();
            assert_eq!(page.operations.len(), 2);
            assert!(page.operations.iter().all(|op| op.group == "fleet"));
            assert!(page.operations[0].context.is_empty());
            assert_eq!(
                page.operations[1].context.get("local"),
                Some(&page.operations[0].id.seq)
            );
            Ok(())
        })
        .unwrap();
    node.send(&peer);
    assert_eq!(peer.policy().schedule, ScheduleMode::TakeTurns);
    assert!(peer.policy().keep_conversations_together);
}

#[test]
fn retired_subagent_operation_replays_and_acknowledges_without_projection() {
    let node = Node::new("local", 41);
    let authority = node.authority.clone();
    let signer = node.signer.clone();
    node.store
        .write_blocking(move |db| {
            let op = journal::append(
                db,
                &authority,
                &signer,
                Domain::Policy,
                "/subagents_share_account".into(),
                json!({"profile":"fleet","desired":{"mode":"set","value":false}}),
                1,
            )
            .unwrap();
            op.verify(&signer.verifying_key()).unwrap();
            replicate::validate_operation(&op).unwrap();
            assert!(journal::apply_builtin(db, &authority, &op.id).unwrap());
            assert!(!journal::apply_builtin(db, &authority, &op.id).unwrap());
            assert!(
                journal::candidates(db, "fleet", &op.key)
                    .unwrap()
                    .is_empty()
            );
            assert_eq!(journal::operation(db, &op.id).unwrap().unwrap(), op);
            assert!(journal::pending(db, Domain::Policy, 10).unwrap().is_empty());
            assert_eq!(
                settings::materialize(db, "local", false)?,
                RoutingPolicy::default()
            );
            assert!(
                replicate::append(
                    db,
                    &authority,
                    &signer,
                    "fleet".into(),
                    op.key.clone(),
                    DesiredValue::Set(json!(true)),
                    2,
                )
                .is_err()
            );
            Ok(())
        })
        .unwrap();
}

#[test]
fn retired_operations_received_from_old_peer_do_not_block_catchup() {
    for (key, profile) in [("/subagents_share_account", "machine:old"), ("/cost_context/anthropic~1*", "fleet")] {
        let mut old = Node::new("old", 42);
        let mut new = Node::new("new", 43);
        old.trust(&new);
        new.trust(&old);
        let authority = old.authority.clone();
        let signer = old.signer.clone();
        let retired = old
            .store
            .write_blocking(move |db| {
                Ok(journal::append(
                    db,
                    &authority,
                    &signer,
                    Domain::Policy,
                    key.into(),
                    json!({"profile":profile,"desired":{"mode":"set","value":true}}),
                    1,
                )
                .unwrap())
            })
            .unwrap();
        old.set("fleet", "/schedule", DesiredValue::Set(json!("take_turns")));
        old.send(&new);
        assert_eq!(new.policy().schedule, ScheduleMode::TakeTurns, "{key}");
        let old_key = old.signer.verifying_key();
        new.store
            .write_blocking(move |db| {
                let stored = journal::operation(db, &retired.id).unwrap().unwrap();
                assert_eq!(stored, retired);
                stored.verify(&old_key).unwrap();
                assert!(journal::candidates(db, profile, &stored.key).unwrap().is_empty());
                assert!(journal::pending(db, Domain::Policy, 10).unwrap().is_empty());
                Ok(())
            })
            .unwrap();
    }
}

#[test]
fn auto_compaction_replicates_fleet_default_and_independent_machine_override() {
    let mut a = Node::new("a", 1);
    let mut b = Node::new("b", 2);
    a.trust(&b); b.trust(&a);
    assert!(b.policy().auto_compaction, "native OMP default is on");
    a.set("fleet", "/auto_compaction", DesiredValue::Set(json!(false)));
    a.send(&b);
    assert!(!b.policy().auto_compaction);
    b.set("machine:b", "/auto_compaction", DesiredValue::Set(json!(true)));
    b.send(&a);
    assert!(b.policy().auto_compaction);
    assert!(!a.policy().auto_compaction);
    b.set("machine:b", "/auto_compaction", DesiredValue::Inherit);
    assert!(!b.policy().auto_compaction);
    a.set("fleet", "/auto_compaction", DesiredValue::Default);
    a.send(&b);
    assert!(b.policy().auto_compaction);
    assert!(settings::validate_edit("fleet", "/auto_compaction", &DesiredValue::Set(json!("on"))).is_err());
    assert!(settings::validate_edit("fleet", "/cost_context/anthropic~1*", &DesiredValue::Set(json!(true))).is_err());
    // Extended Context is a separate native setting, off by default like OMP.
    assert!(!b.policy().extended_context);
    b.set("machine:b", "/extended_context", DesiredValue::Set(json!(true)));
    assert!(b.policy().extended_context && b.policy().auto_compaction);
    assert!(!a.policy().extended_context);
}

#[test]
fn prewalk_fields_replicate_and_inherit_independently() {
    let mut a = Node::new("a", 1);
    let mut b = Node::new("b", 2);
    a.trust(&b); b.trust(&a);
    a.set("fleet", "/prewalk/enabled", DesiredValue::Set(json!(false)));
    a.set("fleet", "/prewalk/target", DesiredValue::Set(json!("@slow")));
    a.send(&b);
    assert!(!b.policy().prewalk.enabled);
    assert_eq!(b.policy().prewalk.target, "@slow");
    b.set("machine:b", "/prewalk/enabled", DesiredValue::Set(json!(true)));
    b.send(&a);
    assert!(b.policy().prewalk.enabled);
    assert!(!a.policy().prewalk.enabled);
    assert_eq!(b.policy().prewalk.target, "@slow");
    b.set("machine:b", "/prewalk/target", DesiredValue::Set(json!("gpt-6-luna")));
    a.set("fleet", "/prewalk/target", DesiredValue::Set(json!("@smol")));
    a.send(&b);
    assert_eq!(b.policy().prewalk.target, "gpt-6-luna");
    b.set("machine:b", "/prewalk/target", DesiredValue::Inherit);
    assert_eq!(b.policy().prewalk.target, "@smol");
    assert!(b.policy().prewalk.enabled);
    b.set("machine:b", "/prewalk/enabled", DesiredValue::Inherit);
    assert!(!b.policy().prewalk.enabled);
    assert!(settings::validate_edit("fleet", "/prewalk/target", &DesiredValue::Set(json!("@smol,@slow"))).is_err());
    assert!(settings::validate_edit("fleet", "/prewalk/target", &DesiredValue::Set(json!("*"))).is_err());
}

#[test]
fn auto_model_availability_and_new_thread_default_replicate_independently() {
    let mut legacy = serde_json::to_value(RoutingPolicy::default()).unwrap();
    legacy["auto_model"] = json!({"enabled": false});
    let legacy: RoutingPolicy = serde_json::from_value(legacy).unwrap();
    assert!(!legacy.auto_model.enabled);
    assert!(legacy.auto_model.default_for_new_threads);
    assert!(RoutingPolicy::default().auto_model.default_for_new_threads);
    let mut a = Node::new("a", 1);
    let mut b = Node::new("b", 2);
    a.trust(&b); b.trust(&a);
    a.set("fleet", "/auto_model/enabled", DesiredValue::Set(json!(true)));
    a.set("fleet", "/auto_model/default_for_new_threads", DesiredValue::Set(json!(false)));
    a.send(&b);
    assert!(b.policy().auto_model.enabled);
    assert!(!b.policy().auto_model.default_for_new_threads);
    b.set("machine:b", "/auto_model/enabled", DesiredValue::Set(json!(false)));
    b.set("machine:b", "/auto_model/default_for_new_threads", DesiredValue::Set(json!(true)));
    b.send(&a);
    assert!(!b.policy().auto_model.enabled);
    assert!(b.policy().auto_model.default_for_new_threads);
    assert!(a.policy().auto_model.enabled);
    assert!(!a.policy().auto_model.default_for_new_threads);
    b.set("machine:b", "/auto_model/default_for_new_threads", DesiredValue::Inherit);
    assert!(!b.policy().auto_model.default_for_new_threads);
    assert!(!b.policy().auto_model.enabled);
    b.set("machine:b", "/auto_model/default_for_new_threads", DesiredValue::Default);
    assert!(b.policy().auto_model.default_for_new_threads);
    b.set("machine:b", "/auto_model/default_for_new_threads", DesiredValue::Inherit);
    b.set("machine:b", "/auto_model/enabled", DesiredValue::Inherit);
    b.send(&a);
    assert_eq!(a.policy(), b.policy());
    let encoded = serde_json::to_value(b.policy()).unwrap();
    let decoded: RoutingPolicy = serde_json::from_value(encoded).unwrap();
    assert!(decoded.auto_model.enabled);
    assert!(!decoded.auto_model.default_for_new_threads);
    assert!(settings::validate_edit("fleet", "/auto_model/default_for_new_threads", &DesiredValue::Set(json!("true"))).is_err());
}

#[test]
fn prescribed_roles_allow_route_changes_and_resets_but_not_custom_identities() {
    let node = Node::new("roles-machine", 35);
    node.set("fleet", "/roles/default", DesiredValue::Set(json!({"primary":"main", "fallbacks":[]})));
    node.set("fleet", "/roles/judge", DesiredValue::Set(json!({"primary":"classifier", "fallbacks":["main"]})));
    let policy = node.store.policy().unwrap().policy;
    assert_eq!(policy::resolve_role(&policy, &policy::RoleName::new("judge"), |_| true).unwrap().primary.as_str(), "classifier");
    assert!(settings::field_parts("roles/custom").is_err());
    assert!(!settings::valid_prewalk_target("@custom"));
    assert!(policy::resolve_role(&policy, &policy::RoleName::new("custom"), |_| true).is_none());
    node.set("fleet", "/roles/judge", DesiredValue::Default);
    let policy = node.store.policy().unwrap().policy;
    assert_eq!(policy::resolve_role(&policy, &policy::RoleName::new("judge"), |_| true).unwrap().primary.as_str(), "main");
    assert!(settings::field_parts("roles/judge").is_ok());
}

#[test]
fn review_and_council_routes_preserve_fleet_and_machine_composition() {
    let node = Node::new("roles-machine", 36);
    node.set("fleet", "/roles/default", DesiredValue::Set(json!({"primary":"main", "fallbacks":[]})));
    node.set("fleet", "/roles/slow", DesiredValue::Set(json!({"primary":"deep", "fallbacks":[]})));
    for name in ["review", "council-1", "council-2", "council-3"] {
        assert!(settings::field_parts(&format!("roles/{name}")).is_ok());
        assert!(settings::valid_prewalk_target(&format!("@{name}")));
        let field = format!("/roles/{name}");
        node.set("fleet", &field, DesiredValue::Set(json!({"primary":"fleet-reviewer", "fallbacks":["backup"]})));
        node.set("machine:roles-machine", &field, DesiredValue::Set(json!({"primary":"machine-reviewer", "fallbacks":[]})));
        let effective = node.store.policy().unwrap().policy;
        assert_eq!(policy::resolve_role(&effective, &policy::RoleName::new(name), |_| true).unwrap().primary.as_str(), "machine-reviewer");
        node.set("machine:roles-machine", &field, DesiredValue::Inherit);
        let effective = node.store.policy().unwrap().policy;
        let route = policy::resolve_role(&effective, &policy::RoleName::new(name), |_| true).unwrap();
        assert_eq!(route.primary.as_str(), "fleet-reviewer");
        assert_eq!(route.fallbacks[0].as_str(), "backup");
        node.set("fleet", &field, DesiredValue::Default);
        let effective = node.store.policy().unwrap().policy;
        let resolved = policy::resolve_role(&effective, &policy::RoleName::new(name), |_| true);
        if name == "review" {
            assert_eq!(resolved.unwrap().primary.as_str(), "deep");
        } else {
            assert!(resolved.is_none());
        }
    }
}

#[test]
fn api_key_fallback_defaults_on_round_trips_and_replicates_with_machine_override() {
    let mut stored = serde_json::to_value(RoutingPolicy::default()).unwrap();
    assert_eq!(stored["api_key_fallback"], json!(true));
    stored.as_object_mut().unwrap().remove("api_key_fallback");
    let decoded: RoutingPolicy = serde_json::from_value(stored).unwrap();
    assert!(decoded.api_key_fallback, "a stored policy without the field means on");
    assert_eq!(settings::canonical_field("api_key_fallback").unwrap(), "/api_key_fallback");
    assert!(settings::needs_fleet_capability("/api_key_fallback"));
    assert!(settings::validate_edit("fleet", "/api_key_fallback", &DesiredValue::Set(json!("off"))).is_err());
    let mut a = Node::new("a", 51);
    let mut b = Node::new("b", 52);
    a.trust(&b); b.trust(&a);
    assert!(b.policy().api_key_fallback);
    a.set("fleet", "/api_key_fallback", DesiredValue::Set(json!(false)));
    a.send(&b);
    assert!(!b.policy().api_key_fallback);
    b.set("machine:b", "/api_key_fallback", DesiredValue::Set(json!(true)));
    b.send(&a);
    assert!(b.policy().api_key_fallback);
    assert!(!a.policy().api_key_fallback);
    b.set("machine:b", "/api_key_fallback", DesiredValue::Inherit);
    assert!(!b.policy().api_key_fallback);
    a.set("fleet", "/api_key_fallback", DesiredValue::Default);
    a.send(&b);
    assert!(b.policy().api_key_fallback);
}

#[test]
fn newer_policy_fields_replicate_without_blocking_catchup_or_applying() {
    let mut newer = Node::new("newer", 53);
    let mut older = Node::new("older", 54);
    newer.trust(&older);
    older.trust(&newer);
    let authority = newer.authority.clone();
    let signer = newer.signer.clone();
    let future = newer
        .store
        .write_blocking(move |db| {
            // Malformed or non-portable unknown fields are still refused.
            for (key, value) in [
                ("future_setting", json!(true)),
                ("/future~2setting", json!(true)),
                ("/future/a/b/c", json!(true)),
                ("/future_endpoint", json!("http://localhost:8080")),
            ] {
                assert!(journal::append(db, &authority, &signer, Domain::Policy, key.into(),
                    json!({"profile":"fleet","desired":{"mode":"set","value":value}}), 1).is_err(), "{key}");
            }
            assert!(journal::append(db, &authority, &signer, Domain::Policy, "/future_setting".into(),
                json!({"profile":"bad profile","desired":{"mode":"set","value":true}}), 1).is_err());
            Ok(journal::append(db, &authority, &signer, Domain::Policy, "/future_setting".into(),
                json!({"profile":"fleet","desired":{"mode":"set","value":{"nested":1}}}), 1).unwrap())
        })
        .unwrap();
    // Authoring an unknown field through policy edits stays impossible.
    assert!(settings::validate_edit("fleet", "/future_setting", &DesiredValue::Set(json!(true))).is_err());
    newer.set("fleet", "/schedule", DesiredValue::Set(json!("take_turns")));
    newer.send(&older);
    assert_eq!(older.policy().schedule, ScheduleMode::TakeTurns, "later edits are not blocked");
    let key = newer.signer.verifying_key();
    older
        .store
        .write_blocking(move |db| {
            let stored = journal::operation(db, &future.id).unwrap().unwrap();
            stored.verify(&key).unwrap();
            // Kept and projected for when this machine learns the field, never applied now.
            assert_eq!(journal::candidates(db, "fleet", "/future_setting").unwrap().len(), 1);
            let snapshot = settings::snapshot(db, "older")?;
            assert!(snapshot.overrides.is_empty() && snapshot.conflicts.is_empty());
            assert_eq!(snapshot.policy.schedule, ScheduleMode::TakeTurns);
            Ok(())
        })
        .unwrap();
}

#[test]
fn solo_capability_gated_field_is_not_promoted_to_unconfirmed_members() {
    let mut node = Node::new("local", 55);
    let mut peer = Node::new("peer", 56);
    node.trust(&peer);
    peer.trust(&node);
    let authority = node.authority.clone();
    let signer = node.signer.clone();
    node.store
        .write_blocking(move |db| {
            let mut solo = authority.clone();
            solo.group = replicate::solo_group("local");
            replicate::append(db, &solo, &signer, "fleet".into(), "/api_key_fallback".into(), DesiredValue::Set(json!(false)), 1).unwrap();
            replicate::append(db, &solo, &signer, "fleet".into(), "/schedule".into(), DesiredValue::Set(json!("take_turns")), 2).unwrap();
            replicate::promote(db, &authority, &signer, 3).unwrap();
            let known = BTreeMap::from([(Domain::Policy, BTreeMap::new())]);
            let accepted = BTreeMap::from([(Domain::Policy, ["local".into(), "peer".into()].into_iter().collect())]);
            let page = exchange::page(db, &authority, "peer", &known, &accepted).unwrap();
            assert_eq!(page.operations.iter().map(|op| op.key.as_str()).collect::<Vec<_>>(), ["/schedule"]);
            Ok(())
        })
        .unwrap();
    assert!(!node.policy().api_key_fallback, "the solo choice still applies here");
    node.send(&peer);
    assert!(peer.policy().api_key_fallback);
    assert_eq!(peer.policy().schedule, ScheduleMode::TakeTurns);
    // A later fleet edit, once allowed, supersedes the retained solo choice.
    node.set("fleet", "/api_key_fallback", DesiredValue::Set(json!(true)));
    assert!(node.policy().api_key_fallback);
    let conflicts = node.store.write_blocking(|db| Ok(settings::snapshot(db, "local")?.conflicts)).unwrap();
    assert!(conflicts.is_empty(), "{conflicts:?}");
    node.send(&peer);
    assert!(peer.policy().api_key_fallback);
}
