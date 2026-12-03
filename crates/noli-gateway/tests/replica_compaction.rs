#![allow(clippy::unwrap_used, clippy::expect_used)]
use std::{collections::BTreeMap, sync::Arc};

use ed25519_dalek::SigningKey;
use noli_gateway::{
    canonical::{Count, UsageReport},
    ids::MachineId,
    ledger::{
        AttemptStatus, CostKind, RequestStatus,
        aggregate::{Machines, Query, Totals, UsageReader, UsageSource, bundle_totals},
        retention,
        store::GatewayStore,
    },
    replica::{
        Authority, Domain, Envelope, Member, Operation, ReplicaError, UsageValue, compaction,
        domains, exchange, journal,
        projects::{self, ProjectMetadata},
        usage::{self, Attribution, FleetUsageSource, RequestRecord, RequestValue, UsageRecord},
    },
};
use rusqlite::{Connection, params};
use serde_json::{Value, json};

const NOW: i64 = 100 * 86_400_000;
fn query() -> Query {
    Query {
        from_ms: i64::MIN,
        to_ms: i64::MAX,
        machines: Machines::Fleet,
        accounts: None,
        models: None,
        thread_id: None,
        component: None,
    }
}
struct Node {
    _dir: tempfile::TempDir,
    store: Arc<GatewayStore>,
    db: Connection,
    auth: Authority,
    key: SigningKey,
}
impl Node {
    fn new(author: &str, seed: u8) -> Self {
        let dir = tempfile::tempdir().unwrap();
        let store = Arc::new(GatewayStore::open(dir.path()).unwrap());
        let db = Connection::open(store.path()).unwrap();
        db.execute_batch("PRAGMA foreign_keys=ON;").unwrap();
        let key = SigningKey::from_bytes(&[seed; 32]);
        let auth = Authority {
            group: "fleet".into(),
            local_author: author.into(),
            local_key: key.verifying_key(),
            members: BTreeMap::new(),
        };
        Self {
            _dir: dir,
            store,
            db,
            auth,
            key,
        }
    }
    fn peer(&mut self, other: &Self, capable: bool) {
        let id = other.auth.local_author.clone();
        self.auth.members.insert(
            id.clone(),
            Member {
                transport: id.clone(),
                author: id.clone(),
                key: other.key.verifying_key(),
            },
        );
        domains::offer_defaults(&self.db, &self.auth, 0).unwrap();
        compaction::set_capability(&self.db, &self.auth, &id, capable).unwrap();
        // Paired machines exchange offers before signing: a journal that has
        // heard from no member signs nothing (`journal::signing_paused`).
        let authors = exchange::author_offers(&self.db, &self.auth, &id).unwrap();
        let offer = Envelope {
            protocol: exchange::PROTOCOL,
            group: self.auth.group.clone(),
            sender: id.clone(),
            frontier: authors.keys().map(|domain| (*domain, BTreeMap::new())).collect(),
            authors,
            operations: Vec::new(),
            more: false,
        };
        journal::receive(&mut self.db, &self.auth, &id, &offer, 0).unwrap();
    }
    fn append(&mut self, domain: Domain, key: String, value: Value) -> Operation {
        let op =
            journal::append(&mut self.db, &self.auth, &self.key, domain, key, value, 10).unwrap();
        journal::apply_builtin(&mut self.db, &self.auth, &op.id).unwrap();
        op
    }
    fn request(&mut self, id: &str, created: i64, caller: &str, tokens: u64) -> Vec<Operation> {
        let (attempt, request) = values(&self.auth.local_author, id, created, caller, tokens);
        vec![
            self.append(Domain::Usage, format!("attempt-{id}"), attempt),
            self.append(Domain::Usage, format!("request:{id}"), request),
        ]
    }
    fn reader(&self) -> UsageReader {
        UsageReader::new(self.store.clone(), MachineId::new(&self.auth.local_author))
            .with_source(Arc::new(FleetUsageSource::new(&self.auth.local_author)))
    }
    fn totals(&self) -> Totals {
        // Include this origin's fleet projection as well, to compare the exact
        // signed usage stream independently of the author's local-ledger copy.
        let source = FleetUsageSource::new("observer");
        let mut totals = Totals::default();
        for bundle in source.bundles(&self.db, &query()).unwrap() {
            totals.merge(&bundle_totals(&bundle));
        }
        totals
    }
    async fn retain(&self, now: i64) {
        loop {
            let report = self.store.retain_usage(now, 1000).await.unwrap();
            if report.requests < 1000 && report.hours < 1000 {
                break;
            }
        }
    }
    async fn local_request(&mut self, id: &str, created: i64, tokens: u64) {
        use noli_gateway::{
            accounts::{AccountRecord, AccountState, AccountStore, SecretSyncScope},
            auth::SecretRef,
            caller::{CallerIdentity, CallerKind, TokenScope},
            canonical::WireProtocol,
            ids::{AccountId, AttemptId, RequestId},
            ledger::{AttemptOutcome, Ledger, NewAttempt, NewRequest, RequestOutcome},
            policy::ScheduleMode,
            pricing::normalize,
            provider::{Channel, ProviderFamily},
            router::ReasonCode,
        };
        let account = AccountId::new("account");
        self.store
            .upsert(AccountRecord {
                id: account.clone(),
                family: ProviderFamily::OpenAi,
                channel: Channel::ApiKey { workspace_id: None },
                label: "Account".into(),
                plan: None,
                secret: SecretRef::for_account(&account),
                state: AccountState::Ready,
                origin: MachineId::new(&self.auth.local_author),
                sync: SecretSyncScope::Fleet,
                created_ms: 0,
                updated_ms: 0,
            })
            .unwrap();
        let identity = CallerIdentity {
            machine: MachineId::new("b"),
            kind: CallerKind::ManagedSession {
                thread_id: "thread".into(),
                binding_id: "binding".into(),
                native_session_id: "session".into(),
            },
            scope: TokenScope {
                models: None,
                budget_usd_micros: None,
                expires_ms: i64::MAX,
            },
        };
        let caller = CallerIdentity {
            machine: MachineId::new(&self.auth.local_author),
            scope: identity.scope.clone(),
            kind: CallerKind::Remote {
                origin: Box::new(identity),
                peer: MachineId::new("b"),
            },
        };
        let request = self
            .store
            .begin_request(NewRequest {
                id: RequestId::new(id),
                origin: MachineId::new(&self.auth.local_author),
                caller,
                subagent_hint: None,
                project_id: None,
                fleet_project_id: None,
                client_protocol: WireProtocol::OpenAiResponses,
                requested_model: "model".into(),
                resolved_model: None,
                created_ms: created,
            })
            .await
            .unwrap();
        let attempt = self
            .store
            .begin_attempt(NewAttempt {
                id: AttemptId::new(format!("attempt-{id}")),
                request: request.clone(),
                n: 1,
                account,
                provider: ProviderFamily::OpenAi,
                channel: Channel::ApiKey { workspace_id: None },
                upstream_model: "model".into(),
                upstream_protocol: WireProtocol::OpenAiResponses,
                route_reason: ReasonCode::ColdPick(ScheduleMode::Balanced),
                started_ms: created,
                injected_tools: Vec::new(),
            })
            .await
            .unwrap();
        let accounting = normalize::account(
            ProviderFamily::OpenAi,
            WireProtocol::OpenAiResponses,
            Some(&json!({"input_tokens":tokens,"output_tokens":2})),
            &normalize::UsageApplicability::default(),
        );
        self.store
            .finish_attempt(
                &attempt,
                AttemptOutcome {
                    status: AttemptStatus::Succeeded,
                    http_status: Some(200),
                    failure: None,
                    error_class: None,
                    retry_after_ms: None,
                    upstream_response_id: Some(format!("response-{id}")),
                    usage: UsageReport {
                        input: Count::Reported(tokens),
                        output: Count::Reported(2),
                        ..UsageReport::default()
                    },
                    accounting,
                    finished_ms: created + 10,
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
                    first_byte_ms: None,
                    finished_ms: created + 10,
                },
            )
            .await
            .unwrap();
        usage::publish_pending(&mut self.db, &self.auth, &self.key, created + 20).unwrap();
        self.apply();
    }
    fn emit(&mut self, now: i64) -> Option<compaction::Checkpoint> {
        compaction::emit(&mut self.db, &self.auth, &self.key, now).unwrap()
    }
    fn apply(&mut self) {
        for domain in [Domain::Usage, Domain::Policy, Domain::UsageProjects] {
            loop {
                let ids = journal::ready(&self.db, &self.auth, domain, 256).unwrap();
                if ids.is_empty() {
                    break;
                }
                journal::apply_batch(&mut self.db, &self.auth, &ids, journal::project_builtin)
                    .unwrap();
            }
        }
    }
    fn count(&self, sql: &str) -> i64 {
        self.db.query_row(sql, [], |r| r.get(0)).unwrap()
    }
}
fn values(origin: &str, id: &str, created: i64, caller: &str, tokens: u64) -> (Value, Value) {
    let caller = Attribution {
        machine: caller.into(),
        project: None,
        fleet_project: None,
        thread: Some(format!("thread-{}", tokens % 7)),
        task: None,
        component: None,
    };
    let attempt = UsageValue {
        origin: origin.into(),
        attempt_id: format!("attempt-{id}"),
        record: UsageRecord {
            request_id: id.into(),
            n: 1,
            created_ms: created,
            started_ms: created,
            finished_ms: created + 10,
            caller: caller.clone(),
            account_id: "account".into(),
            account_label: "Account".into(),
            provider: "openai".into(),
            model: "model".into(),
            status: AttemptStatus::Succeeded,
            http_status: Some(200),
            failure: None,
            usage: UsageReport {
                input: Count::Reported(tokens),
                output: Count::Reported(2),
                ..UsageReport::default()
            },
            accounting: None,
            latency_ms: Some(10),
            ttft_ms: Some(2),
            cost_micros: Some(tokens),
            cost_partial: tokens % 2 == 1,
            cost_kind: CostKind::ApiEstimate,
            price_card_id: None,
            response_id: Some(format!("response:{id}")),
        },
    };
    let request = RequestValue {
        origin: origin.into(),
        request_id: id.into(),
        record: RequestRecord {
            created_ms: created,
            finished_ms: created + 10,
            caller,
            model: "model".into(),
            status: RequestStatus::Succeeded,
            attempts: 1,
        },
    };
    (
        serde_json::to_value(attempt).unwrap(),
        serde_json::to_value(request).unwrap(),
    )
}
fn page(sender: &Node, receiver: &Node) -> Envelope {
    exchange::page(
        &sender.db,
        &sender.auth,
        &receiver.auth.local_author,
        &journal::frontiers(&receiver.db).unwrap(),
        &exchange::author_offers(&receiver.db, &receiver.auth, &sender.auth.local_author).unwrap(),
    )
    .unwrap()
}
fn transfer(sender: &Node, receiver: &mut Node) {
    loop {
        let p = page(sender, receiver);
        journal::receive(
            &mut receiver.db,
            &receiver.auth,
            &sender.auth.local_author,
            &p,
            20,
        )
        .unwrap();
        receiver.apply();
        if !p.more {
            break;
        }
    }
}
fn checkpoint_ack(node: &mut Node, peer: &Node, c: &compaction::Checkpoint) {
    compaction::acknowledge(
        &node.db,
        &node.auth,
        &peer.auth.local_author,
        &BTreeMap::from([(c.author.clone(), c.through_seq)]),
    )
    .unwrap();
}

#[tokio::test]
async fn legacy_members_disable_compaction_and_never_receive_checkpoints() {
    let mut a = Node::new("a", 1);
    let mut b = Node::new("b", 2);
    a.peer(&b, false);
    b.peer(&a, true);
    a.request("old", 10, "b", 7);
    a.retain(NOW).await;
    assert!(a.emit(NOW).is_none());
    assert!(!compaction::enabled(&a.db, &a.auth).unwrap());
    assert_eq!(compaction::prune(&mut a.db, &a.auth, NOW).unwrap(), 0);
    compaction::set_capability(&a.db, &a.auth, "b", true).unwrap();
    let c = a.emit(NOW).unwrap();
    transfer(&a, &mut b);
    compaction::set_capability(&a.db, &a.auth, "b", false).unwrap();
    assert!(
        compaction::outgoing(
            &a.db,
            &a.auth,
            "b",
            &BTreeMap::from([("a".into(), c.through_seq)]),
            &BTreeMap::new()
        )
        .unwrap()
        .is_empty()
    );
    assert_eq!(
        a.count("SELECT COUNT(*) FROM replica_ops WHERE domain='gateway.usage'"),
        2
    );
    // Durable capability receipts, and explicit usage revocation, are both used.
    assert!(!compaction::capable(&Connection::open(a.store.path()).unwrap(), "b").unwrap());
    domains::set_grant(&a.db, &a.auth, "b", Domain::Usage, false, NOW).unwrap();
    assert!(compaction::enabled(&a.db, &a.auth).unwrap());
}

#[tokio::test]
async fn only_fully_compacted_noninterleaved_prefixes_are_checkpointed() {
    let mut a = Node::new("a", 1);
    a.request("old", 10, "b", 7);
    a.request("young", NOW, "b", 8);
    a.request("suffix", 20, "b", 9);
    a.retain(NOW).await;
    let c = a.emit(NOW).unwrap();
    assert_eq!(c.through_seq, 2);
    // Origin rollups already contain the compacted suffix, but the checkpoint
    // must not include it, or bootstrap + tail would double count that request.
    let mut fresh = Node::new("b", 2);
    fresh.peer(&a, true);
    a.peer(&fresh, true);
    fresh.reader().initialize().unwrap();
    compaction::receive(
        &mut fresh.db,
        &fresh.auth,
        "a",
        std::slice::from_ref(&c),
        NOW,
    )
    .unwrap();
    assert_eq!(fresh.totals().requests, 1);
    assert_eq!(fresh.totals().input.value, 7);
    assert!(a.emit(NOW).is_none());
    a.retain(NOW + retention::RAW_RETENTION_MS + 100).await;
    let cumulative = a.emit(NOW + retention::RAW_RETENTION_MS + 100).unwrap();
    assert_eq!(cumulative.through_seq, 6);
    let mut newer = Node::new("c", 3);
    newer.peer(&a, true);
    compaction::receive(&mut newer.db, &newer.auth, "a", &[cumulative], NOW).unwrap();
    assert_eq!(newer.totals(), a.totals());
    assert_eq!(newer.totals().requests, 3);
}

#[tokio::test]
async fn a_request_straddling_an_unready_range_keeps_the_entire_prefix_raw() {
    let mut a = Node::new("a", 1);
    let (attempt, request) = values("a", "straddling", 10, "b", 7);
    a.append(Domain::Usage, "attempt-straddling".into(), attempt);
    a.request("young", NOW, "b", 8);
    a.append(Domain::Usage, "request:straddling".into(), request);
    a.retain(NOW).await;
    assert!(a.emit(NOW).is_none());
    a.retain(NOW + retention::RAW_RETENTION_MS + 100).await;
    assert_eq!(
        a.emit(NOW + retention::RAW_RETENTION_MS + 100)
            .unwrap()
            .through_seq,
        4
    );
}

#[tokio::test]
async fn bootstrap_before_projection_initialization_keeps_caller_totals() {
    let mut a = Node::new("a", 1);
    a.request("old", 10, "b", 7);
    a.retain(NOW).await;
    let c = a.emit(NOW).unwrap();
    let mut b = Node::new("b", 2);
    b.peer(&a, true);
    compaction::receive(&mut b.db, &b.auth, "a", &[c], NOW).unwrap();
    b.reader().initialize().unwrap();
    let threads = b.reader().threads().unwrap();
    assert_eq!(threads.len(), 1);
    assert_eq!(threads["thread-0"].requests, 1);
    assert_eq!(threads["thread-0"].input.value, 7);
}

#[tokio::test]
async fn local_ledger_author_matches_checkpoint_and_tail_bootstrap() {
    let mut a = Node::new("a", 1);
    let mut b = Node::new("b", 2);
    a.peer(&b, true);
    b.peer(&a, true);
    a.reader().initialize().unwrap();
    b.reader().initialize().unwrap();
    a.local_request("old", 10, 7).await;
    a.local_request("tail", NOW, 11).await;
    transfer(&a, &mut b);
    a.retain(NOW).await;
    b.retain(NOW).await;
    let c = a.emit(NOW).unwrap();
    let expected = a.reader().overview(query()).unwrap();
    assert_eq!(b.reader().overview(query()).unwrap(), expected);
    let mut fresh = Node::new("b", 2);
    fresh.peer(&a, true);
    fresh.reader().initialize().unwrap();
    compaction::receive(&mut fresh.db, &fresh.auth, "a", &[c], NOW).unwrap();
    transfer(&a, &mut fresh);
    assert_eq!(fresh.reader().overview(query()).unwrap(), expected);
    assert_eq!(
        fresh.reader().threads().unwrap(),
        b.reader().threads().unwrap()
    );
}

#[tokio::test]
async fn checkpoint_bootstrap_matches_author_and_long_lived_node_without_double_counting() {
    let mut a = Node::new("a", 1);
    let mut b = Node::new("b", 2);
    a.peer(&b, true);
    b.peer(&a, true);
    b.reader().initialize().unwrap();
    let old = a.request("old", 10, "b", 7);
    a.append(
        Domain::Policy,
        "/schedule".into(),
        json!({"profile":"fleet","desired":{"mode":"set","value":"balanced"}}),
    );
    let initial = page(&a, &b);
    transfer(&a, &mut b);
    a.retain(NOW).await;
    b.retain(NOW).await;
    let c = a.emit(NOW).unwrap();
    a.request("tail", NOW, "b", 11);
    transfer(&a, &mut b);
    let expected = b.totals();
    let threads = b.reader().threads().unwrap();
    assert_eq!(expected, a.totals());
    // Receipt frontiers alone are insufficient: all members must also have a
    // durable checkpoint before any one of them can drop the bootstrap source.
    assert_eq!(compaction::prune(&mut a.db, &a.auth, NOW).unwrap(), 0);
    let out = compaction::outgoing(
        &a.db,
        &a.auth,
        "b",
        &journal::frontier(&b.db, Domain::Usage).unwrap(),
        &BTreeMap::new(),
    )
    .unwrap();
    assert_eq!(out, vec![c.clone()]);
    assert_eq!(
        compaction::receive(&mut b.db, &b.auth, "a", &out, NOW).unwrap(),
        0
    );
    assert_eq!(b.totals(), expected);
    checkpoint_ack(&mut a, &b, &c);
    checkpoint_ack(&mut b, &a, &c);
    assert_eq!(compaction::prune(&mut a.db, &a.auth, NOW).unwrap(), 0);
    transfer(&b, &mut a);
    assert_eq!(compaction::prune(&mut a.db, &a.auth, NOW).unwrap(), 2);
    assert_eq!(compaction::prune(&mut b.db, &b.auth, NOW).unwrap(), 2);
    assert_eq!(journal::frontier(&a.db, Domain::Usage).unwrap()["a"], 5);
    assert_eq!(
        a.count("SELECT COUNT(*) FROM replica_ops WHERE domain='gateway.policy'"),
        1
    );
    assert_eq!(
        b.count("SELECT COUNT(*) FROM replica_applied WHERE domain='gateway.policy'"),
        1
    );
    assert!(
        compaction::outgoing(
            &a.db,
            &a.auth,
            "b",
            &journal::frontier(&b.db, Domain::Usage).unwrap(),
            &BTreeMap::from([("a".into(), 2)])
        )
        .unwrap()
        .is_empty()
    );
    let mut fresh = Node::new("b", 2);
    fresh.peer(&a, true);
    fresh.reader().initialize().unwrap();
    let bootstrap =
        compaction::outgoing(&a.db, &a.auth, "b", &BTreeMap::new(), &BTreeMap::new()).unwrap();
    assert_eq!(
        compaction::receive(&mut fresh.db, &fresh.auth, "a", &bootstrap, NOW).unwrap(),
        1
    );
    transfer(&a, &mut fresh);
    assert_eq!(fresh.totals(), expected);
    assert_eq!(fresh.reader().threads().unwrap(), threads);
    // A stored checkpoint remains forwardable by a member other than its author.
    let mut d = Node::new("d", 4);
    d.peer(&a, true);
    d.peer(&b, true);
    b.peer(&d, true);
    let forwarded =
        compaction::outgoing(&b.db, &b.auth, "d", &BTreeMap::new(), &BTreeMap::new()).unwrap();
    assert_eq!(
        compaction::receive(&mut d.db, &d.auth, "b", &forwarded, NOW).unwrap(),
        1
    );
    assert_eq!(d.totals().requests, 1);
    // Reject partial heads atomically rather than combining overlapping totals.
    let mut partial = Node::new("c", 3);
    partial.peer(&a, true);
    a.peer(&partial, true);
    let mut p = initial;
    p.operations = vec![old[0].clone()];
    p.more = false;
    journal::receive(&mut partial.db, &partial.auth, "a", &p, NOW).unwrap();
    assert!(matches!(
        compaction::receive(
            &mut partial.db,
            &partial.auth,
            "a",
            std::slice::from_ref(&c),
            NOW
        ),
        Err(ReplicaError::MissingContext)
    ));
    assert_eq!(
        partial.count("SELECT COUNT(*) FROM replica_usage_checkpoints"),
        0
    );
    // A covered replay must not abort an envelope that also carries new work.
    let next = a.request("next", NOW + 1, "b", 13);
    let mut replay = page(&a, &fresh);
    replay.operations = [vec![old[0].clone()], next].concat();
    assert_eq!(
        journal::receive(&mut fresh.db, &fresh.auth, "a", &replay, NOW).unwrap(),
        2
    );
    fresh.apply();
    assert_eq!(fresh.totals().requests, 3);
    assert_eq!(journal::frontier(&fresh.db, Domain::Usage).unwrap()["a"], 7);
}

#[tokio::test]
async fn retention_resolution_and_signed_checkpoint_verification_are_preserved() {
    let mut a = Node::new("a", 1);
    a.request("old", 10, "b", 17);
    a.retain(NOW).await;
    assert!(a.emit(NOW).is_some());
    a.request("later", 20, "b", 19);
    a.retain(400 * 86_400_000).await;
    let c = a.emit(400 * 86_400_000).unwrap();
    let mut b = Node::new("b", 2);
    b.peer(&a, true);
    b.reader().initialize().unwrap();
    let mut forged = c.clone();
    forged.through_seq += 1;
    assert!(matches!(
        compaction::receive(&mut b.db, &b.auth, "a", &[forged], NOW),
        Err(ReplicaError::Signature)
    ));
    compaction::receive(&mut b.db, &b.auth, "a", std::slice::from_ref(&c), NOW).unwrap();
    assert_eq!(b.count("SELECT COUNT(*) FROM fleet_usage_hourly"), 0);
    assert_eq!(b.count("SELECT COUNT(*) FROM fleet_usage_daily"), 1);
    assert_eq!(b.totals(), a.totals());
    assert_eq!(
        compaction::receive(&mut b.db, &b.auth, "a", &[c], NOW).unwrap(),
        0
    );
}

#[tokio::test]
async fn checkpoint_caller_contributions_preserve_local_request_precedence() {
    let mut a = Node::new("a", 1);
    a.request("same-request", 10, "b", 7);
    a.retain(NOW).await;
    let c = a.emit(NOW).unwrap();
    let mut b = Node::new("b", 2);
    b.peer(&a, true);
    b.reader().initialize().unwrap();
    let local = Totals {
        requests: 1,
        attempts: 9,
        ..Totals::default()
    };
    let json = serde_json::to_string(&local).unwrap();
    b.db.execute("INSERT INTO usage_caller_requests(request_id,thread_id,origin,local_ledger,created_ms,totals_json) VALUES ('same-request','thread-0','b',1,10,?1)",[&json]).unwrap();
    b.db.execute(
        "INSERT INTO usage_thread_totals(thread_id,totals_json) VALUES ('thread-0',?1)",
        [&json],
    )
    .unwrap();
    compaction::receive(&mut b.db, &b.auth, "a", &[c], NOW).unwrap();
    assert_eq!(
        b.reader().threads().unwrap(),
        BTreeMap::from([("thread-0".into(), local)])
    );
    assert_eq!(
        b.count("SELECT local_ledger FROM usage_caller_requests WHERE request_id='same-request'"),
        1
    );
}

/// The catalog has its own chain: usage checkpoints and pruning neither remove
/// nor block it, and its retained rows still resolve historical usage keys.
#[tokio::test]
async fn project_metadata_survives_usage_compaction_on_its_own_chain() {
    let mut a = Node::new("a", 1);
    let mut b = Node::new("b", 2);
    a.peer(&b, true);
    b.peer(&a, true);
    b.reader().initialize().unwrap();
    a.request("old", 10, "b", 7);
    let noli = ProjectMetadata {
        name: "Noli".into(),
        repository_key: Some("git.example/team/noli".into()),
        icon: None,
    };
    assert!(projects::publish(&mut a.db, &a.auth, &a.key, &[("project".into(), noli.clone())], 10).unwrap());
    transfer(&a, &mut b);
    a.retain(NOW).await;
    b.retain(NOW).await;
    let c = a.emit(NOW).unwrap();
    a.request("tail", NOW, "b", 11);
    transfer(&a, &mut b);
    let out = compaction::outgoing(
        &a.db,
        &a.auth,
        "b",
        &journal::frontier(&b.db, Domain::Usage).unwrap(),
        &BTreeMap::new(),
    )
    .unwrap();
    assert_eq!(out, vec![c.clone()]);
    compaction::receive(&mut b.db, &b.auth, "a", &out, NOW).unwrap();
    checkpoint_ack(&mut a, &b, &c);
    checkpoint_ack(&mut b, &a, &c);
    transfer(&b, &mut a);
    assert_eq!(compaction::prune(&mut a.db, &a.auth, NOW).unwrap(), 2);
    assert_eq!(compaction::prune(&mut b.db, &b.auth, NOW).unwrap(), 2);
    let key = [("a".to_string(), "project".to_string())];
    let row = |metadata: &ProjectMetadata| vec![("a".to_string(), "project".to_string(), metadata.clone())];
    for node in [&a, &b] {
        assert_eq!(node.count("SELECT COUNT(*) FROM replica_ops WHERE domain='gateway.usage_projects'"), 1);
        assert_eq!(projects::lookup(&node.db, &node.auth, &key).unwrap(), row(&noli));
        assert_eq!(journal::frontier(&node.db, Domain::UsageProjects).unwrap()["a"], 3);
    }
    // The catalog chain continues past the usage checkpoint base.
    let renamed = ProjectMetadata { name: "Noli Mobile".into(), ..noli.clone() };
    assert!(projects::publish(&mut a.db, &a.auth, &a.key, &[("project".into(), renamed.clone())], NOW).unwrap());
    transfer(&a, &mut b);
    assert_eq!(projects::lookup(&b.db, &b.auth, &key).unwrap(), row(&renamed));
    // A member bootstrapped from the checkpoint still receives the whole catalog.
    let mut fresh = Node::new("b", 2);
    fresh.peer(&a, true);
    fresh.reader().initialize().unwrap();
    let bootstrap =
        compaction::outgoing(&a.db, &a.auth, "b", &BTreeMap::new(), &BTreeMap::new()).unwrap();
    assert_eq!(compaction::receive(&mut fresh.db, &fresh.auth, "a", &bootstrap, NOW).unwrap(), 1);
    transfer(&a, &mut fresh);
    assert_eq!(projects::lookup(&fresh.db, &fresh.auth, &key).unwrap(), row(&renamed));
    assert_eq!(fresh.count("SELECT COUNT(*) FROM replica_ops WHERE domain='gateway.usage_projects'"), 2);
}

fn seed(node: &mut Node, requests: usize) {
    let tx = node.db.transaction().unwrap();
    for n in 0..requests {
        let id = format!("synthetic-request-{n:08}");
        let (attempt, request) =
            values(&node.auth.local_author, &id, 10, "caller", n as u64 % 1000);
        for (key, payload) in [
            (format!("attempt-{id}"), attempt),
            (format!("request:{id}"), request),
        ] {
            let op = journal::append_in_transaction(
                &tx,
                &node.auth,
                &node.key,
                Domain::Usage,
                key,
                payload,
                10,
            )
            .unwrap();
            usage::apply(&tx, &op).unwrap();
            tx.execute(
                "INSERT INTO replica_applied(domain,author,seq) VALUES ('gateway.usage',?1,?2)",
                params![op.id.author, op.id.seq as i64],
            )
            .unwrap();
        }
    }
    tx.commit().unwrap();
}
async fn payload_measurement(requests: usize) {
    let mut a = Node::new("a", 1);
    seed(&mut a, requests);
    let before =
        a.count("SELECT COALESCE(SUM(length(CAST(payload_json AS BLOB))),0) FROM replica_ops");
    assert_eq!(
        a.count("SELECT COALESCE(SUM(length(CAST(payload_json AS BLOB))),0) FROM fleet_attempts"),
        0
    );
    assert_eq!(
        a.count("SELECT COALESCE(SUM(length(CAST(payload_json AS BLOB))),0) FROM fleet_requests"),
        0
    );
    a.retain(NOW).await;
    let expected = a.totals();
    let c = a.emit(NOW).unwrap();
    assert_eq!(
        compaction::prune(&mut a.db, &a.auth, NOW).unwrap(),
        requests * 2
    );
    let after =
        a.count("SELECT COALESCE(SUM(length(CAST(payload_json AS BLOB))),0) FROM replica_ops");
    assert_eq!(after, 0);
    assert_eq!(
        a.count("SELECT COALESCE(SUM(length(CAST(payload_json AS BLOB))),0) FROM fleet_requests"),
        0
    );
    assert_eq!(a.count("SELECT COUNT(*) FROM fleet_attempts"), 0);
    assert!(a.count("PRAGMA freelist_count") > 0);
    assert!(
        c.payload.len() < 3 * 1024 * 1024,
        "checkpoint was {} bytes",
        c.payload.len()
    );
    let pages = a.count("PRAGMA page_count");
    // Reuse the free pages without VACUUM, including signed op references.
    seed(&mut a, requests);
    assert_eq!(a.count("PRAGMA page_count"), pages);
    let mut fresh = Node::new("b", 2);
    fresh.peer(&a, true);
    compaction::receive(
        &mut fresh.db,
        &fresh.auth,
        "a",
        std::slice::from_ref(&c),
        NOW,
    )
    .unwrap();
    assert_eq!(fresh.totals(), expected);
    eprintln!(
        "compaction payload measurement: ops={}, op_payload_bytes_before={before}, op_payload_bytes_after={after}, fleet_payload_bytes=0, checkpoint_bytes={}, free_pages={}",
        requests * 2,
        c.payload.len(),
        a.count("PRAGMA freelist_count")
    );
}
#[tokio::test]
async fn covered_payload_bytes_are_removed_and_pages_reused_without_vacuum() {
    payload_measurement(300).await;
}
#[tokio::test]
#[ignore = "synthetic 75k-op storage and checkpoint measurement"]
async fn measure_75k_op_compaction() {
    payload_measurement(37_500).await;
}

