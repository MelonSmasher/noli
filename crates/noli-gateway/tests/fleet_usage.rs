#![allow(clippy::unwrap_used, clippy::expect_used)]
use ed25519_dalek::SigningKey;
use noli_gateway::{
    accounts::{AccountRecord, AccountState, AccountStore, SecretSyncScope},
    auth::SecretRef,
    caller::{CallerIdentity, CallerKind, Component, TokenScope},
    canonical::{UsageReport, WireProtocol},
    ids::{AccountId, AttemptId, MachineId, RequestId},
    ledger::{
        aggregate::{Dimension, Machines, Quality, Query, UsageReader, bundle_totals, median},
        store::GatewayStore,
        *,
    },
    policy::ScheduleMode,
    pricing::{
        Pricing, Rates,
        normalize::{self, Applicability, UsageApplicability},
    },
    provider::{Channel, ProviderFamily},
    replica::{
        usage::{FleetUsageSource, UsageRecord},
        *,
    },
    router::ReasonCode,
};
use rusqlite::Connection;
use serde_json::{Value, json};
use std::{collections::BTreeMap, sync::Arc};

struct Node {
    dir: tempfile::TempDir,
    store: Arc<GatewayStore>,
    db: Connection,
    key: SigningKey,
    authority: Authority,
}
impl Node {
    fn new(id: &str, seed: u8) -> Self {
        let dir = tempfile::tempdir().unwrap();
        let store = Arc::new(GatewayStore::open(dir.path()).unwrap());
        let db = Connection::open(store.path()).unwrap();
        let key = SigningKey::from_bytes(&[seed; 32]);
        let authority = Authority {
            group: "fleet".into(),
            local_author: id.into(),
            local_key: key.verifying_key(),
            members: BTreeMap::new(),
        };
        Self {
            dir,
            store,
            db,
            key,
            authority,
        }
    }
    fn authorize(&mut self, other: &Self) {
        let author = other.authority.local_author.clone();
        self.authority.members.insert(
            author.clone(),
            Member {
                transport: author.clone(),
                author,
                key: other.key.verifying_key(),
            },
        );
        domains::offer_defaults(&self.db, &self.authority, 0).unwrap();
    }
    fn reader(&self) -> UsageReader {
        UsageReader::new(
            self.store.clone(),
            MachineId::new(&self.authority.local_author),
        )
        .with_source(Arc::new(FleetUsageSource::new(
            &self.authority.local_author,
        )))
    }
    fn publish(&mut self) -> usize {
        usage::publish_pending(&mut self.db, &self.authority, &self.key, 900_000).unwrap()
    }
    fn apply(&mut self) {
        for domain in [Domain::Usage, Domain::Policy] {
            for id in journal::ready(&self.db, &self.authority, domain, 256).unwrap() {
                journal::apply_builtin(&mut self.db, &self.authority, &id).unwrap();
            }
        }
    }
    fn policy(&mut self, value: &str) {
        let op = journal::append(
            &mut self.db,
            &self.authority,
            &self.key,
            Domain::Policy,
            "/schedule".into(),
            json!({"profile":"fleet","desired":{"mode":"set","value":value}}),
            1,
        )
        .unwrap();
        journal::apply_builtin(&mut self.db, &self.authority, &op.id).unwrap();
    }
    fn restart(&mut self) {
        self.store = Arc::new(GatewayStore::open(self.dir.path()).unwrap());
        self.db = Connection::open(self.store.path()).unwrap();
    }
    async fn record(&self, at: i64, subscription: bool, n: u64) -> (RequestId, AttemptId) {
        let account = AccountId::generate();
        self.store
            .upsert(AccountRecord {
                id: account.clone(),
                family: ProviderFamily::OpenAi,
                channel: if subscription {
                    Channel::Subscription
                } else {
                    Channel::ApiKey { workspace_id: None }
                },
                label: "Work plan".into(),
                plan: None,
                secret: SecretRef::for_account(&account),
                state: AccountState::Ready,
                origin: MachineId::new(&self.authority.local_author),
                sync: SecretSyncScope::Fleet,
                created_ms: 0,
                updated_ms: 0,
            })
            .unwrap();
        let request = self
            .store
            .begin_request(NewRequest {
                id: RequestId::generate(),
                origin: MachineId::new(&self.authority.local_author),
                caller: CallerIdentity {
                    machine: MachineId::new(&self.authority.local_author),
                    kind: CallerKind::Background {
                        component: Component::ThreadTitle,
                        task_id: "same-task".into(),
                    },
                    scope: TokenScope {
                        models: None,
                        budget_usd_micros: None,
                        expires_ms: i64::MAX,
                    },
                },
                subagent_hint: None,
                project_id: Some("same-project".into()),
                fleet_project_id: None,
                client_protocol: WireProtocol::OpenAiResponses,
                requested_model: "model".into(),
                resolved_model: None,
                created_ms: at,
            })
            .await
            .unwrap();
        let attempt = self
            .store
            .begin_attempt(NewAttempt {
                id: AttemptId::generate(),
                request: request.clone(),
                n: 1,
                account,
                provider: ProviderFamily::OpenAi,
                channel: if subscription {
                    Channel::Subscription
                } else {
                    Channel::ApiKey { workspace_id: None }
                },
                upstream_model: "model".into(),
                upstream_protocol: WireProtocol::OpenAiResponses,
                route_reason: ReasonCode::ColdPick(ScheduleMode::Balanced),
                started_ms: at,
                injected_tools: Default::default(),
            })
            .await
            .unwrap();
        self.store.mark_first_byte(&attempt, at + 2);
        let mut accounting = normalize::account(
            ProviderFamily::OpenAi,
            WireProtocol::OpenAiResponses,
            Some(&json!({"input_tokens":n,"output_tokens":2})),
            &UsageApplicability {
                cache_read: Applicability::Applicable,
                cache_write_5m: Applicability::NotApplicable,
                cache_write_1h: Applicability::NotApplicable,
                reasoning: Applicability::Applicable,
                images: Applicability::NotApplicable,
                web_search_calls: Applicability::NotApplicable,
                observed_output_images: None,
            },
        );
        accounting.completeness = normalize::UsageCompleteness::Complete;
        self.store
            .finish_attempt(
                &attempt,
                AttemptOutcome {
                    status: AttemptStatus::Succeeded,
                    http_status: Some(200),
                    failure: None,
                    error_class: None,
                    retry_after_ms: None,
                    upstream_response_id: Some("response".into()),
                    usage: UsageReport {
                        input: accounting.input.canonical(),
                        output: accounting.output.canonical(),
                        cache_read: accounting.cache_read.canonical(),
                        cache_write: accounting.cache_write.canonical(),
                        cache_write_5m: accounting.cache_write_5m.canonical(),
                        cache_write_1h: accounting.cache_write_1h.canonical(),
                        reasoning: accounting.reasoning.canonical(),
                        images: accounting.images.canonical(),
                        web_search_calls: accounting.web_search_calls.canonical(),
                    },
                    accounting,
                    finished_ms: at + 10,
                },
            )
            .await
            .unwrap();
        self.store
            .finish_request(
                &request,
                RequestOutcome {
                    status: RequestStatus::Succeeded,
                    resolved_model: None,
                    first_byte_ms: Some(at + 2),
                    finished_ms: at + 10,
                },
            )
            .await
            .unwrap();
        (request, attempt)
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
fn query(machines: Machines) -> Query {
    Query {
        from_ms: 0,
        to_ms: i64::MAX,
        machines,
        accounts: None,
        models: None,
        thread_id: None,
        component: None,
    }
}
fn transfer(a: &Node, b: &mut Node) -> usize {
    let page = exchange::page(
        &a.db,
        &a.authority,
        &b.authority.local_author,
        &journal::frontiers(&b.db).unwrap(),
        &exchange::author_offers(&b.db, &b.authority, &a.authority.local_author).unwrap(),
    )
    .unwrap();
    journal::receive(
        &mut b.db,
        &b.authority,
        &a.authority.local_author,
        &page,
        1_000_000,
    )
    .unwrap()
}
#[tokio::test]
async fn three_node_usage_and_policy_converge_after_offline_replay_and_restart() {
    let [mut a, mut b, mut c] = fleet();
    a.policy("balanced");
    b.policy("lowest_cost");
    c.policy("balanced");
    a.record(10, false, 10).await;
    b.record(20, true, 20).await;
    c.record(30, false, 30).await;
    for node in [&mut a, &mut b, &mut c] {
        assert_eq!(node.publish(), 2);
        node.apply();
        assert_eq!(node.publish(), 0);
    }
    transfer(&a, &mut b);
    b.apply();
    transfer(&b, &mut a);
    a.apply();
    // C's offline finalization remains durable, and catch-up can crash between
    // receipt and application without counting a row twice.
    transfer(&a, &mut c);
    c.restart();
    assert_eq!(transfer(&a, &mut c), 0);
    c.apply();
    transfer(&c, &mut b);
    b.apply();
    transfer(&b, &mut a);
    a.apply();
    for node in [&a, &b, &c] {
        let conflicts: Vec<PolicyConflict> = journal::policy_conflicts(&node.db).unwrap();
        assert_eq!(conflicts.len(), 1);
        assert_eq!(conflicts[0].candidates.len(), 3);
        let total = node.reader().overview(query(Machines::Fleet)).unwrap();
        assert_eq!(
            (total.requests, total.attempts, total.input.value()),
            (3, 3, Some(60))
        );
        assert_eq!((total.failures, total.output.value()), (0, Some(6)));
        assert!(matches!(total.input.quality(), Quality::Reported));
        assert_eq!((median(&total.ttft), median(&total.latency)), (Some(2), Some(16)));
        let local = node
            .reader()
            .overview(query(Machines::ThisMachine))
            .unwrap();
        assert_eq!(local.requests, 1);
        assert_eq!((local.attempts, local.failures, local.output.value()), (1, 0, Some(2)));
        let local_input = match node.authority.local_author.as_str() {
            "a" => 10,
            "b" => 20,
            "c" => 30,
            _ => unreachable!(),
        };
        assert_eq!(local.input.value(), Some(local_input));
        let expected_costs = if node.authority.local_author == "b" { (Some(0), None) } else { (None, Some(0)) };
        assert_eq!((local.api.value(), local.subscription.value()), expected_costs);
        assert_eq!(
            node.reader()
                .overview(query(Machines::Only(vec!["b".into()])))
                .unwrap()
                .input
                .value(),
            Some(20)
        );
        assert_eq!(
            node.reader()
                .breakdown(query(Machines::Fleet), Dimension::Project, 100)
                .unwrap()
                .len(),
            3
        );
        assert_eq!(
            node.reader()
                .requests(query(Machines::Fleet), None, 100)
                .unwrap()
                .0
                .len(),
            3
        );
        let freshness = node.reader().freshness(query(Machines::Fleet)).unwrap();
        assert!(
            freshness
                .iter()
                .filter(|(_, _, local)| !local)
                .all(|(_, time, _)| *time == Some(1_000_000))
        );
    }
    a.policy("balanced");
    transfer(&a, &mut b);
    b.apply();
    transfer(&b, &mut c);
    c.apply();
    for node in [&a, &b, &c] {
        assert!(journal::policy_conflicts(&node.db).unwrap().is_empty());
    }
}
#[tokio::test]
async fn pinned_cost_quality_and_account_label_survive_retention_before_publication() {
    let [mut a, mut b, _] = fleet();
    let price = Pricing::new(a.store.clone())
        .set(
            "openai/model".into(),
            Rates {
                input: Some(1.0),
                output: Some(2.0),
                ..Default::default()
            },
            0,
            0,
        )
        .unwrap();
    let (_, attempt) = a.record(10, false, 100).await;
    let local = a.reader().overview(query(Machines::Fleet)).unwrap();
    assert_eq!(local.input.value(), Some(100));
    assert!(matches!(local.input.quality(), Quality::Reported));
    assert_eq!(local.cache_read.value(), Some(0));
    assert!(matches!(local.cache_read.quality(), Quality::Estimated));
    assert_eq!(local.api.value(), Some(104));
    assert!(matches!(local.api.quality(), Quality::Estimated));
    assert_eq!(local.subscription.value(), Some(0));
    assert!(matches!(local.subscription.quality(), Quality::Estimated));
    assert_eq!(median(&local.ttft), Some(2));
    assert_eq!(median(&local.latency), Some(16));
    let payload: String =
        a.db.query_row(
            "SELECT payload_json FROM usage_outbox WHERE attempt_id=?1",
            [attempt.as_str()],
            |r| r.get(0),
        )
        .unwrap();
    let record: UsageRecord = serde_json::from_str(&payload).unwrap();
    assert_eq!(record.cost_micros, Some(104));
    let account = record.account_id.clone();
    assert!(b.store.get(&AccountId::new(&account)).is_none());
    assert_eq!(record.price_card_id, Some(price.id));
    assert_eq!(
        record.accounting.unwrap().cache_read,
        normalize::Counter::ZeroByContract
    );
    Pricing::new(a.store.clone())
        .set(
            "openai/model".into(),
            Rates {
                input: Some(99.0),
                output: Some(99.0),
                ..Default::default()
            },
            100,
            100,
        )
        .unwrap();
    a.store.retain_usage(100 * 86_400_000, 100).await.unwrap();
    a.restart();
    assert_eq!(a.publish(), 2);
    transfer(&a, &mut b);
    b.apply();
    let remote = b
        .reader()
        .overview(query(Machines::Only(vec!["a".into()])))
        .unwrap();
    assert_eq!(remote, local);
    let details = b
        .reader()
        .requests(query(Machines::Fleet), None, 100)
        .unwrap()
        .0;
    assert_eq!(details[0].attempts[0].account_label, "Work plan");
    let scoped = query(Machines::Only(vec!["a".into()]));
    let accounts = b.reader().breakdown(scoped.clone(), Dimension::Account, 10).unwrap();
    assert_eq!(accounts.len(), 1);
    assert_eq!((&accounts[0].key, accounts[0].label.as_str()), (&account, "Work plan"));
    assert_eq!(b.store.retain_usage(100 * 86_400_000, 100).await.unwrap().requests, 1);
    b.restart();
    assert_eq!(b.reader().breakdown(scoped.clone(), Dimension::Account, 10).unwrap(), accounts);
    assert_eq!(b.reader().overview(scoped.clone()).unwrap(), remote);
    b.store.retain_usage(400 * 86_400_000, 100).await.unwrap();
    let mut expected = accounts;
    expected[0].totals.interval.as_mut().unwrap().resolution = noli_gateway::ledger::aggregate::Resolution::Day;
    assert_eq!(b.reader().breakdown(scoped, Dimension::Account, 10).unwrap(), expected);
}
#[tokio::test]
async fn revoked_author_cannot_be_laundered_or_applied_after_durable_receive() {
    let [mut a, mut b, mut c] = fleet();
    a.record(10, false, 10).await;
    b.record(20, false, 20).await;
    a.publish();
    b.publish();
    transfer(&a, &mut b);
    transfer(&a, &mut c);
    domains::set_grant(&c.db, &c.authority, "a", Domain::Usage, false, 5).unwrap();
    let id = journal::pending(&c.db, Domain::Usage, 1).unwrap().remove(0);
    assert!(matches!(
        journal::apply_builtin(&mut c.db, &c.authority, &id),
        Err(ReplicaError::Unauthorized)
    ));
    transfer(&b, &mut c);
    c.apply();
    assert_eq!(
        c.reader()
            .overview(query(Machines::Fleet))
            .unwrap()
            .input
            .value(),
        Some(20)
    );
    a.record(30, false, 30).await;
    a.publish();
    transfer(&a, &mut b);
    transfer(&b, &mut c);
    c.apply();
    assert_eq!(
        c.reader()
            .overview(query(Machines::Fleet))
            .unwrap()
            .attempts,
        1
    );
    domains::set_grant(&c.db, &c.authority, "a", Domain::Usage, true, 6).unwrap();
    transfer(&b, &mut c);
    c.apply();
    assert_eq!(
        c.reader()
            .overview(query(Machines::Fleet))
            .unwrap()
            .attempts,
        3
    );
}
#[tokio::test]
async fn outbox_append_failure_rolls_back_without_losing_or_duplicating_events() {
    let [mut a, _, _] = fleet();
    a.record(10, false, 10).await;
    a.db.execute_batch("CREATE TRIGGER reject_usage BEFORE INSERT ON replica_ops BEGIN SELECT RAISE(ABORT,'unavailable'); END;").unwrap();
    assert!(usage::publish_pending(&mut a.db, &a.authority, &a.key, 100).is_err());
    assert_eq!(
        a.db.query_row("SELECT COUNT(*) FROM usage_outbox", [], |r| r
            .get::<_, i64>(0))
            .unwrap(),
        1
    );
    a.db.execute_batch("DROP TRIGGER reject_usage;").unwrap();
    a.restart();
    assert_eq!(a.publish(), 2);
    assert_eq!(a.publish(), 0);
    assert_eq!(
        a.db.query_row("SELECT COUNT(*) FROM replica_ops", [], |r| r
            .get::<_, i64>(0))
            .unwrap(),
        2
    );
}
#[tokio::test]
async fn closed_usage_schema_and_deserialization_reject_secret_material_everywhere() {
    fn closed(v: &Value) {
        match v {
            Value::Object(o) => {
                if o.get("type").and_then(Value::as_str) == Some("object") {
                    assert_eq!(o.get("additionalProperties"), Some(&Value::Bool(false)));
                }
                if let Some(Value::Object(properties)) = o.get("properties") {
                    for key in properties.keys() {
                        assert!(
                            ![
                                "secret",
                                "credential",
                                "access_token",
                                "refresh_token",
                                "authorization",
                                "headers",
                                "channel",
                                "payload"
                            ]
                            .contains(&key.as_str())
                        );
                    }
                }
                for child in o.values() {
                    closed(child);
                }
            }
            Value::Array(a) => {
                for child in a {
                    closed(child);
                }
            }
            _ => {}
        }
    }
    closed(&serde_json::to_value(schemars::schema_for!(UsageValue)).unwrap());
    closed(&serde_json::to_value(schemars::schema_for!(usage::UsageEvent)).unwrap());
    closed(
        &serde_json::to_value(schemars::schema_for!(noli_gateway::secrets_sync::SecretOp)).unwrap(),
    );
    closed(
        &serde_json::to_value(schemars::schema_for!(
            noli_gateway::replica::serve::ServeOffer
        ))
        .unwrap(),
    );
    let [mut a, mut b, _] = fleet();
    a.record(10, false, 10).await;
    a.publish();
    let op = journal::operation(
        &a.db,
        &journal::pending(&a.db, Domain::Usage, 1).unwrap()[0],
    )
    .unwrap()
    .unwrap();
    op.verify(&a.key.verifying_key()).unwrap();
    let mut untyped = op.clone();
    untyped.domain = Domain::Serve;
    untyped.key = noli_gateway::replica::serve::OFFER_KEY.into();
    untyped.payload = json!({"access_token":"fixture-not-a-secret"});
    // Serve has a closed typed consumer: secret-bearing payloads never sign.
    assert!(untyped.sign(&a.key).is_err());
    untyped.payload = json!({"models":[],"access_token":"fixture-not-a-secret"});
    assert!(untyped.sign(&a.key).is_err());
    untyped.domain = Domain::Secrets;
    assert!(untyped.sign(&a.key).is_err());
    for path in [
        "",
        "/record",
        "/record/caller",
        "/record/usage",
        "/record/usage/input",
        "/record/accounting",
        "/record/accounting/input",
    ] {
        let mut forged = op.clone();
        forged
            .payload
            .pointer_mut(path)
            .unwrap()
            .as_object_mut()
            .unwrap()
            .insert("access_token".into(), json!("fixture-not-a-secret"));
        assert!(forged.sign(&a.key).is_err(), "{path}");
    }
    let mut forged = op;
    forged.payload["origin"] = json!("b");
    assert!(forged.sign(&a.key).is_err());
    assert_eq!(transfer(&a, &mut b), 2);
    b.apply();
    assert_eq!(
        b.reader()
            .overview(query(Machines::Fleet))
            .unwrap()
            .attempts,
        1
    );
}

async fn begin(
    node: &Node,
    request_id: &str,
    attempt_id: &str,
    remote: Option<&str>,
) -> (RequestId, AttemptId) {
    let machine = MachineId::new(&node.authority.local_author);
    let mut caller = CallerIdentity {
        machine: machine.clone(),
        kind: CallerKind::ManagedSession {
            thread_id: "same-thread".into(),
            binding_id: "binding".into(),
            native_session_id: "session".into(),
        },
        scope: TokenScope {
            models: None,
            budget_usd_micros: None,
            expires_ms: i64::MAX,
        },
    };
    if let Some(remote) = remote {
        let mut origin = caller.clone();
        origin.machine = MachineId::new(remote);
        caller.kind = CallerKind::Remote {
            peer: MachineId::new(remote),
            origin: Box::new(origin),
        };
    }
    let r = node
        .store
        .begin_request(NewRequest {
            id: RequestId::new(request_id),
            origin: machine,
            caller,
            subagent_hint: None,
            project_id: Some("project".into()),
            fleet_project_id: None,
            client_protocol: WireProtocol::OpenAiResponses,
            requested_model: "model".into(),
            resolved_model: None,
            created_ms: 10,
        })
        .await
        .unwrap();
    let a = node
        .store
        .begin_attempt(NewAttempt {
            id: AttemptId::new(attempt_id),
            request: r.clone(),
            n: 1,
            account: AccountId::new("account"),
            provider: ProviderFamily::OpenAi,
            channel: Channel::ApiKey { workspace_id: None },
            upstream_model: "model".into(),
            upstream_protocol: WireProtocol::OpenAiResponses,
            route_reason: ReasonCode::ColdPick(ScheduleMode::Balanced),
            started_ms: 10,
            injected_tools: Default::default(),
        })
        .await
        .unwrap();
    (r, a)
}

fn failed(at: i64) -> AttemptOutcome {
    AttemptOutcome {
        status: AttemptStatus::FailedBeforeDelivery,
        http_status: Some(500),
        failure: None,
        error_class: None,
        retry_after_ms: None,
        upstream_response_id: None,
        usage: UsageReport::default(),
        accounting: Default::default(),
        finished_ms: at,
    }
}

#[tokio::test]
async fn retry_bundles_count_request_once_and_colliding_origin_ids_remain_distinct() {
    let [mut a, mut b, mut c] = fleet();
    let (request, first) = begin(&a, "same-request", "same-attempt", Some("c")).await;
    a.store.finish_attempt(&first, failed(20)).await.unwrap();
    let second = a
        .store
        .begin_attempt(NewAttempt {
            id: AttemptId::new("second"),
            request: request.clone(),
            n: 2,
            account: AccountId::new("other-account"),
            provider: ProviderFamily::OpenAi,
            channel: Channel::ApiKey { workspace_id: None },
            upstream_model: "other-model".into(),
            upstream_protocol: WireProtocol::OpenAiResponses,
            route_reason: ReasonCode::ColdPick(ScheduleMode::Balanced),
            started_ms: 21,
            injected_tools: Default::default(),
        })
        .await
        .unwrap();
    a.store
        .finish_attempt(
            &second,
            AttemptOutcome {
                status: AttemptStatus::Succeeded,
                ..failed(30)
            },
        )
        .await
        .unwrap();
    a.store
        .finish_request(
            &request,
            RequestOutcome {
                status: RequestStatus::Succeeded,
                resolved_model: Some("resolved-other-model".into()),
                first_byte_ms: None,
                finished_ms: 30,
            },
        )
        .await
        .unwrap();
    let (_, other) = begin(&b, "same-request", "same-attempt", None).await;
    b.store.finish_attempt(&other, failed(20)).await.unwrap();
    a.publish();
    b.publish();
    transfer(&a, &mut c);
    transfer(&b, &mut c);
    c.apply();
    let totals = c.reader().overview(query(Machines::Fleet)).unwrap();
    assert_eq!(
        (totals.requests, totals.attempts, totals.failures),
        (2, 3, 2)
    );
    assert_eq!(totals.input.value(), None);
    assert!(matches!(totals.input.quality(), Quality::Unknown));
    assert_eq!(totals.api.value(), None);
    assert!(matches!(totals.api.quality(), Quality::Unknown));
    assert_eq!(median(&totals.ttft), None);
    assert_eq!(median(&totals.latency), Some(16));
    for (account, model, expected_requests, expected_failures) in [
        ("account", "model", 0, 1),
        ("other-account", "other-model", 1, 0),
    ] {
        for filter_account in [true, false] {
            let mut scoped = query(Machines::Only(vec!["a".into()]));
            if filter_account {
                scoped.accounts = Some(vec![account.into()]);
            } else {
                scoped.models = Some(vec![model.into()]);
            }
            let local = a.reader().overview(scoped.clone()).unwrap();
            let remote = c.reader().overview(scoped.clone()).unwrap();
            assert_eq!(remote, local);
            assert_eq!(
                (remote.requests, remote.attempts, remote.failures),
                (expected_requests, 1, expected_failures)
            );
            let expected_model = if expected_requests == 0 {
                model
            } else {
                "resolved-other-model"
            };
            for node in [&a, &c] {
                let (rows, next) = node.reader().requests(scoped.clone(), None, 10).unwrap();
                assert!(next.is_none());
                assert_eq!(rows.len(), 1);
                assert_eq!(rows[0].model, expected_model);
                assert_eq!(rows[0].attempts.len(), 1);
                assert_eq!(rows[0].bundle.groups.len(), 1);
                assert_eq!(rows[0].bundle.groups[0].dimensions.account, account);
                assert_eq!(rows[0].bundle.groups[0].dimensions.model, model);
                let mut expected = remote.clone();
                expected.interval = None;
                assert_eq!(bundle_totals(&rows[0].bundle), expected);
            }
        }
    }
    assert_eq!(transfer(&a, &mut c), 0);
    assert_eq!(transfer(&b, &mut c), 0);
    c.restart();
    c.apply();
    assert_eq!(c.reader().overview(query(Machines::Fleet)).unwrap(), totals);
    let details = c
        .reader()
        .requests(query(Machines::Only(vec!["a".into()])), None, 10)
        .unwrap()
        .0;
    assert_eq!(details[0].attempts.len(), 2);
    assert_eq!(details[0].model, "resolved-other-model");
    assert_eq!(
        details[0].bundle.dimensions.caller_machine.as_deref(),
        Some("c")
    );
    let local = a
        .reader()
        .breakdown(query(Machines::ThisMachine), Dimension::Thread, 10)
        .unwrap();
    let remote = c
        .reader()
        .breakdown(
            query(Machines::Only(vec!["a".into()])),
            Dimension::Thread,
            10,
        )
        .unwrap();
    assert_eq!(local, remote);
    assert_eq!(
        local[0].key,
        serde_json::to_string(&("c", "same-thread")).unwrap()
    );
}

#[tokio::test]
async fn crash_recovery_and_terminal_write_commit_the_outbox_atomically() {
    let [mut a, mut b, _] = fleet();
    let (_, attempt) = begin(&a, "request", "attempt", None).await;
    a.db.execute_batch("CREATE TRIGGER reject_outbox BEFORE INSERT ON usage_outbox BEGIN SELECT RAISE(ABORT,'unavailable'); END;").unwrap();
    assert!(a.store.finish_attempt(&attempt, failed(20)).await.is_err());
    assert_eq!(
        a.db.query_row("SELECT status FROM attempts WHERE id='attempt'", [], |r| {
            r.get::<_, String>(0)
        })
        .unwrap(),
        "open"
    );
    a.db.execute_batch("DROP TRIGGER reject_outbox;").unwrap();
    a.restart();
    assert_eq!(a.store.recover(30).unwrap().attempts_interrupted, 1);
    assert_eq!(a.store.recover(40).unwrap().attempts_interrupted, 0);
    assert_eq!(a.publish(), 2);
    assert_eq!(a.publish(), 0);
    transfer(&a, &mut b);
    b.apply();
    let remote = b.reader().overview(query(Machines::Fleet)).unwrap();
    assert_eq!(
        (remote.requests, remote.attempts, remote.failures),
        (1, 1, 1)
    );
    assert_eq!(remote.input.value(), None);
    let detail = b
        .reader()
        .requests(query(Machines::Fleet), None, 10)
        .unwrap()
        .0;
    assert_eq!(detail[0].status, "interrupted");
    assert_eq!(detail[0].attempts[0].status, "interrupted");
}

#[tokio::test]
async fn solo_policy_group_keeps_usage_pending_until_authorized_fleet_join() {
    let [mut a, mut b, _] = fleet();
    a.record(10, false, 10).await;
    a.authority.group = "solo.a".into();
    assert_eq!(a.publish(), 0);
    assert_eq!(
        a.db.query_row("SELECT COUNT(*) FROM usage_outbox", [], |r| r
            .get::<_, i64>(0))
            .unwrap(),
        1
    );
    a.restart();
    a.authority.group = "fleet".into();
    assert_eq!(a.publish(), 2);
    transfer(&a, &mut b);
    b.apply();
    assert_eq!(
        b.reader()
            .overview(query(Machines::Fleet))
            .unwrap()
            .attempts,
        1
    );
}


#[tokio::test]
async fn review96_remote_raw_history_expires_without_losing_totals() {
    let [mut a, mut b, _] = fleet();
    a.record(10, false, 100).await;
    a.publish();
    transfer(&a, &mut b);
    b.apply();
    let before = b.reader().overview(query(Machines::Fleet)).unwrap();
    let now = 400 * 86_400_000;
    a.store.retain_usage(now, 100).await.unwrap();
    b.store.retain_usage(now, 100).await.unwrap();
    let local_raw: i64 =
        a.db.query_row("SELECT COUNT(*) FROM attempts", [], |r| r.get(0))
            .unwrap();
    assert_eq!(
        local_raw, 0,
        "positive control: local retention removes raw attempts"
    );
    assert!(
        a.reader()
            .requests(query(Machines::ThisMachine), None, 100)
            .unwrap()
            .0
            .is_empty()
    );
    let raw: i64 =
        b.db.query_row("SELECT COUNT(*) FROM fleet_attempts", [], |r| r.get(0))
            .unwrap();
    assert_eq!(
        raw, 0,
        "remote attempt detail must expire like local attempt detail"
    );
    let after = b.reader().overview(query(Machines::Fleet)).unwrap();
    assert_eq!(
        (after.requests, after.attempts, after.input),
        (before.requests, before.attempts, before.input)
    );
    assert!(
        b.reader()
            .requests(query(Machines::Fleet), None, 100)
            .unwrap()
            .0
            .is_empty()
    );
}

#[tokio::test]
async fn review96_remote_request_status_matches_cancelled_local_request() {
    let [mut a, mut b, _] = fleet();
    let (request, attempt) = begin(&a, "cancelled-request", "failed-attempt", None).await;
    a.store.finish_attempt(&attempt, failed(20)).await.unwrap();
    a.store
        .finish_request(
            &request,
            RequestOutcome {
                status: RequestStatus::Cancelled,
                resolved_model: None,
                first_byte_ms: None,
                finished_ms: 30,
            },
        )
        .await
        .unwrap();
    a.publish();
    transfer(&a, &mut b);
    b.apply();
    let local = a
        .reader()
        .requests(query(Machines::ThisMachine), None, 100)
        .unwrap()
        .0;
    let remote = b
        .reader()
        .requests(query(Machines::Only(vec!["a".into()])), None, 100)
        .unwrap()
        .0;
    assert_eq!(local[0].status, "cancelled");
    assert_eq!(
        remote[0].status, local[0].status,
        "request status is not the last attempt status"
    );
}

#[tokio::test]
async fn review96_request_only_recovery_reaches_receivers_after_attempt_publication() {
    let [mut a, mut b, _] = fleet();
    let (_, attempt) = begin(&a, "interrupted-request", "succeeded-attempt", None).await;
    a.store
        .finish_attempt(
            &attempt,
            AttemptOutcome {
                status: AttemptStatus::Succeeded,
                ..failed(20)
            },
        )
        .await
        .unwrap();
    a.publish();
    transfer(&a, &mut b);
    b.apply();
    a.restart();
    let recovered = a.store.recover(30).unwrap();
    assert_eq!(
        (
            recovered.requests_interrupted,
            recovered.attempts_interrupted
        ),
        (1, 0)
    );
    a.publish();
    transfer(&a, &mut b);
    b.apply();
    let local = a
        .reader()
        .requests(query(Machines::ThisMachine), None, 100)
        .unwrap()
        .0;
    let remote = b
        .reader()
        .requests(query(Machines::Only(vec!["a".into()])), None, 100)
        .unwrap()
        .0;
    assert_eq!(local[0].status, "interrupted");
    assert_eq!(
        remote[0].status, local[0].status,
        "request-only crash recovery must propagate after published attempts"
    );
}

#[tokio::test]
async fn review96_retention_waits_for_attempts_then_keeps_hourly_daily_totals_across_replay() {
    use noli_gateway::ledger::retention::{HOURLY_RETENTION_MS, RAW_RETENTION_MS};
    let [mut a, mut b, _] = fleet();
    let (request, _) = a.record(10, false, 100).await;
    a.publish();
    transfer(&a, &mut b);
    let ids = journal::pending(&b.db, Domain::Usage, 256).unwrap();
    let attempt = journal::operation(&b.db, &ids[0]).unwrap().unwrap();
    journal::apply_builtin(&mut b.db, &b.authority, &ids[1]).unwrap();
    assert_eq!(
        b.store
            .retain_usage(RAW_RETENTION_MS + 100, 1)
            .await
            .unwrap()
            .requests,
        0
    );
    journal::apply_builtin(&mut b.db, &b.authority, &ids[0]).unwrap();
    let before = b.reader().overview(query(Machines::Fleet)).unwrap();
    assert_eq!(
        b.store
            .retain_usage(RAW_RETENTION_MS + 100, 1)
            .await
            .unwrap()
            .requests,
        1
    );
    assert_eq!(
        b.db.query_row("SELECT COUNT(*) FROM fleet_usage_hourly", [], |row| row
            .get::<_, i64>(0))
            .unwrap(),
        1
    );
    assert_eq!(b.reader().overview(query(Machines::Fleet)).unwrap(), before);
    assert_eq!(
        b.reader()
            .overview(query(Machines::Only(vec!["a".into()])))
            .unwrap()
            .input
            .value(),
        Some(100)
    );
    assert_eq!(
        b.reader()
            .overview(query(Machines::ThisMachine))
            .unwrap()
            .attempts,
        0
    );
    assert_eq!(
        b.store
            .retain_usage(HOURLY_RETENTION_MS + 86_400_000, 1)
            .await
            .unwrap()
            .hours,
        1
    );
    assert_eq!(
        b.db.query_row("SELECT COUNT(*) FROM fleet_usage_hourly", [], |row| row
            .get::<_, i64>(0))
            .unwrap(),
        0
    );
    assert_eq!(
        b.db.query_row("SELECT COUNT(*) FROM fleet_usage_daily", [], |row| row
            .get::<_, i64>(0))
            .unwrap(),
        1
    );
    b.restart();
    let retained = b.reader().overview(query(Machines::Fleet)).unwrap();
    assert_eq!(
        (retained.requests, retained.attempts, &retained.input),
        (before.requests, before.attempts, &before.input)
    );
    journal::append(
        &mut a.db,
        &a.authority,
        &a.key,
        Domain::Usage,
        attempt.key,
        attempt.payload,
        2_000_000,
    )
    .unwrap();
    transfer(&a, &mut b);
    b.apply();
    assert!(
        b.reader()
            .requests(query(Machines::Fleet), None, 100)
            .unwrap()
            .0
            .is_empty()
    );
    assert_eq!(
        b.reader().overview(query(Machines::Fleet)).unwrap(),
        retained
    );
    assert!(
        b.db.query_row(
            "SELECT payload_json IS NULL FROM fleet_requests WHERE origin='a' AND request_id=?1",
            [request.as_str()],
            |row| row.get::<_, bool>(0)
        )
        .unwrap()
    );
}

#[tokio::test]
async fn review96_request_state_is_latest_sequence_not_apply_order_or_attempt_status() {
    let [mut a, mut b, _] = fleet();
    let (request, _) = a.record(10, false, 10).await;
    a.publish();
    let original = journal::operation(
        &a.db,
        &journal::pending(&a.db, Domain::Usage, 256).unwrap()[1],
    )
    .unwrap()
    .unwrap();
    let mut value: usage::RequestValue = serde_json::from_value(original.payload).unwrap();
    value.record.status = RequestStatus::Cancelled;
    let newer = journal::append(
        &mut a.db,
        &a.authority,
        &a.key,
        Domain::Usage,
        format!("request:{request}"),
        serde_json::to_value(&value).unwrap(),
        2_000_000,
    )
    .unwrap();
    transfer(&a, &mut b);
    journal::apply_builtin(&mut b.db, &b.authority, &newer.id).unwrap();
    b.apply();
    assert!(!journal::apply_builtin(&mut b.db, &b.authority, &newer.id).unwrap());
    assert_eq!(
        b.reader()
            .requests(query(Machines::Fleet), None, 100)
            .unwrap()
            .0[0]
            .status,
        "cancelled"
    );
    value.record.status = RequestStatus::Interrupted;
    let newest = journal::append(
        &mut a.db,
        &a.authority,
        &a.key,
        Domain::Usage,
        format!("request:{request}"),
        serde_json::to_value(&value).unwrap(),
        3_000_000,
    )
    .unwrap();
    transfer(&a, &mut b);
    b.apply();
    assert_eq!(
        b.reader()
            .requests(query(Machines::Fleet), None, 100)
            .unwrap()
            .0[0]
            .status,
        "interrupted"
    );
    assert_eq!(
        b.db.query_row(
            "SELECT seq FROM fleet_requests WHERE origin='a' AND request_id=?1",
            [request.as_str()],
            |row| row.get::<_, i64>(0)
        )
        .unwrap(),
        newest.id.seq as i64
    );
}

#[tokio::test]
async fn review96_request_only_recovery_and_outbox_rollback_preserve_undispatched_status() {
    let [mut a, mut b, _] = fleet();
    let (request, attempt) = begin(&a, "atomic-request", "atomic-attempt", None).await;
    a.store.finish_attempt(&attempt, failed(20)).await.unwrap();
    a.db.execute_batch("CREATE TRIGGER reject_request_outbox BEFORE INSERT ON usage_request_outbox BEGIN SELECT RAISE(ABORT,'unavailable'); END;").unwrap();
    assert!(
        a.store
            .finish_request(
                &request,
                RequestOutcome {
                    status: RequestStatus::Cancelled,
                    resolved_model: None,
                    first_byte_ms: None,
                    finished_ms: 30
                }
            )
            .await
            .is_err()
    );
    assert_eq!(
        a.db.query_row(
            "SELECT status FROM requests WHERE id=?1",
            [request.as_str()],
            |row| row.get::<_, String>(0)
        )
        .unwrap(),
        "open"
    );
    a.db.execute_batch("DROP TRIGGER reject_request_outbox;")
        .unwrap();
    a.store
        .finish_request(
            &request,
            RequestOutcome {
                status: RequestStatus::Cancelled,
                resolved_model: None,
                first_byte_ms: None,
                finished_ms: 30,
            },
        )
        .await
        .unwrap();
    a = Node::new("a", 1);
    a.authorize(&b);
    transfer(&b, &mut a);
    a.store
        .begin_request(NewRequest {
            id: RequestId::new("undispatched"),
            origin: MachineId::new("a"),
            caller: CallerIdentity {
                machine: MachineId::new("a"),
                kind: CallerKind::Background {
                    component: Component::ThreadTitle,
                    task_id: "title".into(),
                },
                scope: TokenScope {
                    models: None,
                    budget_usd_micros: None,
                    expires_ms: i64::MAX,
                },
            },
            subagent_hint: None,
            project_id: None,
            fleet_project_id: None,
            client_protocol: WireProtocol::OpenAiResponses,
            requested_model: "model".into(),
            resolved_model: None,
            created_ms: 10,
        })
        .await
        .unwrap();
    assert_eq!(a.store.recover(40).unwrap().requests_interrupted, 1);
    assert_eq!(a.publish(), 1);
    transfer(&a, &mut b);
    b.apply();
    let local = a
        .reader()
        .requests(query(Machines::ThisMachine), None, 100)
        .unwrap()
        .0;
    let remote = b
        .reader()
        .requests(query(Machines::Fleet), None, 100)
        .unwrap()
        .0;
    assert_eq!(remote[0].status, local[0].status);
    assert!(remote[0].attempts.is_empty());
    assert_eq!(
        (
            b.reader()
                .overview(query(Machines::Fleet))
                .unwrap()
                .requests,
            b.reader()
                .overview(query(Machines::Fleet))
                .unwrap()
                .attempts
        ),
        (1, 0)
    );
}

#[tokio::test]
async fn partial_reported_usage_timeout_and_lower_bound_cost_survive_replication_and_retention() {
    use noli_gateway::canonical::{GatewayError, TimeoutPhase};
    use normalize::{AccountingReport, Counter, UsageCompleteness};
    let [mut a, mut b, _] = fleet();
    Pricing::new(a.store.clone()).set("openai/model".into(), Rates {
        input: Some(1.0), output: Some(2.0), ..Default::default()
    }, 0, 0).unwrap();
    let (request, attempt) = begin(&a, "partial-request", "partial-attempt", None).await;
    let accounting = AccountingReport {
        completeness: UsageCompleteness::Partial,
        input: Counter::Reported(120), output: Counter::Reported(2),
        cache_read: Counter::Reported(0), cache_write: Counter::NotApplicable,
        cache_write_5m: Counter::NotApplicable, cache_write_1h: Counter::NotApplicable,
        reasoning: Counter::NotApplicable, images: Counter::NotApplicable,
        web_search_calls: Counter::NotApplicable,
    };
    a.store.mark_first_byte(&attempt, 12);
    a.store.finish_attempt(&attempt, AttemptOutcome {
        status: AttemptStatus::FailedAfterDelivery, http_status: Some(200),
        failure: Some(GatewayError::Timeout { phase: TimeoutPhase::StreamIdle }),
        error_class: None, retry_after_ms: None,
        upstream_response_id: Some("partial-response".into()),
        usage: UsageReport { input: accounting.input.canonical(), output: accounting.output.canonical(), ..Default::default() },
        accounting, finished_ms: 20,
    }).await.unwrap();
    a.store.finish_request(&request, RequestOutcome {
        status: RequestStatus::Failed, resolved_model: None, first_byte_ms: Some(12), finished_ms: 20,
    }).await.unwrap();
    let local = a.reader().overview(query(Machines::Fleet)).unwrap();
    assert_eq!(local.input.value(), Some(120));
    assert!(matches!(local.input.quality(), Quality::Reported));
    assert_eq!(local.input.completeness(), UsageCompleteness::Partial);
    assert_eq!(local.api.value(), Some(124)); // Known lower-bound budget debit is not erased.
    assert_eq!(local.api.completeness(), UsageCompleteness::Partial);
    let payload: String = a.db.query_row("SELECT payload_json FROM usage_outbox WHERE attempt_id=?1", [attempt.as_str()], |row| row.get(0)).unwrap();
    let record: UsageRecord = serde_json::from_str(&payload).unwrap();
    assert_eq!(record.http_status, Some(200));
    assert_eq!(record.failure, Some(AttemptFailure::Timeout { phase: TimeoutPhase::StreamIdle }));
    assert_eq!(record.accounting.unwrap(), accounting);
    assert_eq!(a.publish(), 2);
    transfer(&a, &mut b);
    b.apply();
    let remote = b.reader().overview(query(Machines::Fleet)).unwrap();
    assert_eq!(remote, local);
    let details = b.reader().requests(query(Machines::Fleet), None, 10).unwrap().0;
    assert_eq!(details[0].attempts[0].http_status, Some(200));
    assert_eq!(details[0].attempts[0].failure, record.failure);
    a.store.retain_usage(100 * 86_400_000, 100).await.unwrap();
    b.store.retain_usage(100 * 86_400_000, 100).await.unwrap();
    a.restart();
    b.restart();
    assert_eq!(a.reader().overview(query(Machines::Fleet)).unwrap(), local);
    assert_eq!(b.reader().overview(query(Machines::Fleet)).unwrap(), remote);
}

#[tokio::test]
async fn legacy_usage_finality_is_unknown_without_erasing_observed_counters_or_cost() {
    use normalize::UsageCompleteness;
    let [mut a, mut b, _] = fleet();
    Pricing::new(a.store.clone()).set("openai/model".into(), Rates {
        input: Some(1.0), output: Some(2.0), ..Default::default()
    }, 0, 0).unwrap();
    let (_, attempt) = a.record(10, false, 100).await;
    // A historical snapshot lacks the new field, even when its status succeeded.
    let payload: String = a.db.query_row("SELECT payload_json FROM usage_outbox WHERE attempt_id=?1", [attempt.as_str()], |row| row.get(0)).unwrap();
    let mut value: Value = serde_json::from_str(&payload).unwrap();
    value["accounting"].as_object_mut().unwrap().remove("completeness");
    let legacy: UsageRecord = serde_json::from_value(value.clone()).unwrap();
    assert_eq!(legacy.accounting.unwrap().completeness, UsageCompleteness::Unknown);
    a.db.execute("UPDATE usage_outbox SET payload_json=?1 WHERE attempt_id=?2", rusqlite::params![value.to_string(), attempt.as_str()]).unwrap();
    a.publish();
    transfer(&a, &mut b);
    b.apply();
    let remote = b.reader().overview(query(Machines::Fleet)).unwrap();
    assert_eq!(remote.input.value(), Some(100));
    assert!(matches!(remote.input.quality(), Quality::Reported));
    assert_eq!(remote.input.completeness(), UsageCompleteness::Unknown);
    assert_eq!(remote.api.value(), Some(104));
    assert_eq!(remote.api.completeness(), UsageCompleteness::Unknown);
    b.store.retain_usage(100 * 86_400_000, 100).await.unwrap();
    b.restart();
    assert_eq!(b.reader().overview(query(Machines::Fleet)).unwrap(), remote);
}

#[tokio::test]
async fn upstream_diagnostic_roundtrips_replicates_and_restarts_without_provider_payloads() {
    use noli_gateway::canonical::{ErrorClass, GatewayError, ProviderRequestId, UpstreamDiagnostic, UpstreamErrorCode, UpstreamErrorDetail, UpstreamEvent, UpstreamPhase, UpstreamStatusSource};
    let [mut a, mut b, _] = fleet();
    let (request, attempt) = begin(&a, "diagnostic-request", "diagnostic-attempt", None).await;
    let diagnostic = UpstreamDiagnostic {
        phase: UpstreamPhase::WebsocketStream, event: Some(UpstreamEvent::Error),
        code: Some(UpstreamErrorCode::ServerError),
        error_type: Some(UpstreamErrorCode::from_token("fixture-secret https://private.invalid")),
        status_source: UpstreamStatusSource::Inferred, reported_status: None,
        transport_category: Some(noli_gateway::canonical::UpstreamTransportCategory::IoReset), websocket_close_code: None, context_tokens: None,
        detail: Some(UpstreamErrorDetail::ImageDimensionsTooLarge), request_id: ProviderRequestId::parse("req_fleetLocal1"),
        thinking_binding: Some(noli_gateway::canonical::BlockPath { message: 15, content: 0 }),
    };
    let mut ended = failed(20);
    ended.status = AttemptStatus::FailedAfterDelivery;
    ended.http_status = Some(101);
    ended.failure = Some(GatewayError::Upstream {
        class: ErrorClass::Transient, status: 502, retry_after_ms: None, diagnostic: Some(diagnostic),
    });
    a.store.finish_attempt(&attempt, ended).await.unwrap();
    a.store.finish_request(&request, RequestOutcome {
        status: RequestStatus::Failed, resolved_model: None, first_byte_ms: None, finished_ms: 20,
    }).await.unwrap();
    let payload: String = a.db.query_row("SELECT payload_json FROM usage_outbox WHERE attempt_id=?1", [attempt.as_str()], |row| row.get(0)).unwrap();
    assert!(!payload.contains("fixture-secret"));
    assert!(!payload.contains("private.invalid"));
    // Older peers' strict codecs reject the new fields; they stay in the local ledger.
    assert!(!payload.contains("req_fleetLocal1") && !payload.contains("image_dimensions_too_large") && !payload.contains("thinking_binding"), "{payload}");
    let record: UsageRecord = serde_json::from_str(&payload).unwrap();
    let replicated = UpstreamDiagnostic { detail: None, request_id: None, thinking_binding: None, ..diagnostic };
    assert_eq!(record.failure, Some(AttemptFailure::Upstream { diagnostic: replicated }));
    assert_eq!(record.http_status, Some(101));
    let mut old: Value = serde_json::from_str(&payload).unwrap();
    old.as_object_mut().unwrap().remove("failure");
    assert_eq!(serde_json::from_value::<UsageRecord>(old).unwrap().failure, None);
    a.restart();
    assert_eq!(a.publish(), 2);
    let op = journal::pending(&a.db, Domain::Usage, 10).unwrap().into_iter()
        .map(|id| journal::operation(&a.db, &id).unwrap().unwrap())
        .find(|op| op.payload.pointer("/record/failure").is_some()).unwrap();
    for field in ["phase", "event", "code", "error_type", "status_source", "reported_status", "transport_category", "websocket_close_code"] {
        let mut forged = op.clone();
        forged.payload["record"]["failure"]["diagnostic"][field] = json!("fixture-secret");
        assert!(forged.sign(&a.key).is_err(), "{field}");
    }
    for path in ["/record/failure", "/record/failure/diagnostic"] {
        for field in ["message", "payload", "headers", "url", "credential", "access_token"] {
            let mut forged = op.clone();
            forged.payload.pointer_mut(path).unwrap().as_object_mut().unwrap()
                .insert(field.into(), json!("fixture-secret"));
            assert!(forged.sign(&a.key).is_err(), "{path}/{field}");
        }
    }
    assert_eq!(transfer(&a, &mut b), 2);
    b.apply();
    b.restart();
    for (node, local) in [(&a, Some(AttemptFailure::Upstream { diagnostic })), (&b, record.failure)] {
        let details = node.reader().requests(query(Machines::Fleet), None, 10).unwrap().0;
        assert_eq!(details[0].attempts[0].failure, local);
        assert_eq!(details[0].attempts[0].http_status, Some(101));
    }
    let local = a.reader().overview(query(Machines::Fleet)).unwrap();
    let remote = b.reader().overview(query(Machines::Fleet)).unwrap();
    a.store.retain_usage(100 * 86_400_000, 100).await.unwrap();
    b.store.retain_usage(100 * 86_400_000, 100).await.unwrap();
    a.restart();
    b.restart();
    assert_eq!(a.reader().overview(query(Machines::Fleet)).unwrap(), local);
    assert_eq!(b.reader().overview(query(Machines::Fleet)).unwrap(), remote);
    assert!(a.reader().requests(query(Machines::Fleet), None, 10).unwrap().0.is_empty());
    assert!(b.reader().requests(query(Machines::Fleet), None, 10).unwrap().0.is_empty());
}

#[tokio::test]
async fn message_usage_reads_forwarded_fleet_responses_only_for_the_owning_caller() {
    let [mut a, mut b, mut c] = fleet();
    for (node, request_id, attempt_id, remote, response_id) in [
        (&a, "wanted", "wanted-attempt", Some("c"), "remote-response"),
        (&a, "unrequested", "unrequested-attempt", Some("c"), "other-response"),
        (&b, "foreign-caller", "foreign-attempt", None, "remote-response"),
    ] {
        let (_, attempt) = begin(node, request_id, attempt_id, remote).await;
        node.store.finish_attempt(&attempt, AttemptOutcome {
            status: AttemptStatus::Succeeded,
            upstream_response_id: Some(response_id.into()),
            ..failed(30)
        }).await.unwrap();
    }
    a.publish();
    b.publish();
    transfer(&a, &mut c);
    transfer(&b, &mut c);
    c.apply();
    let rows = c.reader().messages("same-thread".into(), vec!["remote-response".into(), "missing".into()]).unwrap();
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].0, "remote-response");
    assert_eq!(rows[0].1, "model");
    assert_eq!((rows[0].2.requests, rows[0].2.attempts, rows[0].2.failures), (1, 1, 0));
    assert_eq!(median(&rows[0].2.latency), Some(32));
    assert!(a.reader().messages("same-thread".into(), vec!["remote-response".into()]).unwrap().is_empty());
    assert!(c.reader().messages("other-thread".into(), vec!["remote-response".into()]).unwrap().is_empty());
    assert!(c.reader().messages("same-thread".into(), vec![]).unwrap().is_empty());
}
