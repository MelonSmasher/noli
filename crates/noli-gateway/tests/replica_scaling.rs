#![allow(clippy::unwrap_used, clippy::expect_used)]
use std::collections::{BTreeMap, BTreeSet};
use std::time::Instant;
use ed25519_dalek::SigningKey;
use noli_gateway::{replica::{Authority, Domain, Envelope, Member, Operation, OpId, ReplicaError, domains, exchange, journal, ops::{DomainAuthors, DomainFrontiers, Frontier}}, ledger::store::GatewayStore};
use rusqlite::{Connection, params};
use serde_json::json;

fn database() -> (tempfile::TempDir, Connection) {
    let dir = tempfile::tempdir().unwrap();
    drop(GatewayStore::open(dir.path()).unwrap());
    let db = Connection::open(dir.path().join("gateway/gateway.db")).unwrap();
    (dir, db)
}
fn authority(id: usize) -> (Authority, SigningKey) {
    let keys: Vec<_> = (0..4).map(|i| SigningKey::from_bytes(&[i + 1; 32])).collect();
    let auth = Authority { group: "fleet".into(), local_author: format!("author{id}"), local_key: keys[id].verifying_key(),
        members: keys.iter().enumerate().filter(|(i, _)| *i != id).map(|(i, key)| {
            let author = format!("author{i}");
            (author.clone(), Member { transport: author.clone(), author, key: key.verifying_key() })
        }).collect() };
    (auth, keys[id].clone())
}
/// These fixtures stand for paired machines that already exchanged offers: a
/// journal that has heard from no member signs nothing (`journal::signing_paused`).
fn heard_from_member(db: &mut Connection, auth: &Authority) {
    if !journal::signing_paused(db, auth).unwrap() { return; }
    let member = auth.members.values().next().unwrap();
    let envelope = Envelope { protocol: exchange::PROTOCOL, group: auth.group.clone(), sender: member.author.clone(),
        frontier: Domain::ALL.into_iter().map(|domain| (domain, Frontier::new())).collect(),
        authors: Domain::ALL.into_iter().map(|domain| (domain, BTreeSet::from([member.author.clone()]))).collect(),
        operations: Vec::new(), more: false };
    journal::receive(db, auth, &member.transport, &envelope, 0).unwrap();
}
fn append(db: &mut Connection, auth: &Authority, key: &SigningKey, value: serde_json::Value) -> Operation {
    heard_from_member(db, auth);
    let field = if value.is_string() { "/accounts/account/prefix" } else { "/accounts/account/weight" };
    journal::append(db, auth, key, Domain::Policy, field.into(), json!({"profile":"fleet","desired":{"mode":"set","value":value}}), 1).unwrap()
}
fn oracle_frontier(db: &Connection, domain: Domain) -> Frontier {
    db.prepare("SELECT author,MAX(seq) FROM replica_ops WHERE domain=?1 GROUP BY author").unwrap()
        .query_map([domain.as_str()], |r| Ok((r.get(0)?, r.get(1)?))).unwrap().collect::<rusqlite::Result<_>>().unwrap()
}
fn oracle_pending(db: &Connection, domain: Domain, limit: usize) -> Vec<OpId> {
    db.prepare("SELECT o.author,o.seq FROM replica_ops o WHERE o.domain=?1 AND NOT EXISTS(SELECT 1 FROM replica_applied a WHERE a.domain=o.domain AND a.author=o.author AND a.seq=o.seq) ORDER BY o.rowid LIMIT ?2").unwrap()
        .query_map(params![domain.as_str(), limit.min(exchange::MAX_PAGE_OPS) as i64], |r| Ok(OpId { author:r.get(0)?, seq:r.get(1)? })).unwrap().collect::<rusqlite::Result<_>>().unwrap()
}
// The original rowid scan is intentionally retained as an independent oracle.
fn oracle_page(db: &Connection, auth: &Authority, peer: &str, known: &DomainFrontiers, accepted: &DomainAuthors) -> Envelope {
    let mut out = exchange::page(db, auth, peer, &BTreeMap::new(), &BTreeMap::new()).unwrap();
    for domain in Domain::ALL {
        if !domains::has_grant(db, peer, domain).unwrap() || !known.contains_key(&domain) { continue; }
        let mut delivered = known[&domain].clone();
        let ids = db.prepare("SELECT author,seq FROM replica_ops WHERE domain=?1 ORDER BY rowid").unwrap()
            .query_map([domain.as_str()], |r| Ok(OpId { author:r.get(0)?, seq:r.get(1)? })).unwrap().collect::<rusqlite::Result<Vec<_>>>().unwrap();
        let (mut count, mut bytes) = (0, 2);
        for id in ids {
            if delivered.get(&id.author).copied().unwrap_or(0) >= id.seq { continue; }
            let op = journal::operation(db, &id).unwrap().unwrap();
            let authorized = id.author == auth.local_author || auth.members.values().any(|m| m.author == id.author && domains::has_grant(db, &m.transport, domain).unwrap());
            if op.group != auth.group || !authorized || !accepted.get(&domain).is_some_and(|a| a.contains(&id.author)) { continue; }
            assert!(op.context.get(&id.author).copied().unwrap_or(0) <= delivered.get(&id.author).copied().unwrap_or(0));
            let next = bytes + op.encoded_len().unwrap() + usize::from(count > 0);
            if count == exchange::MAX_PAGE_OPS || next > exchange::MAX_PAGE_BYTES { out.more = true; break; }
            bytes = next;
            count += 1;
            delivered.insert(id.author, id.seq);
            out.operations.push(op);
        }
    }
    out
}
fn check(db: &Connection, auth: &Authority) {
    for domain in Domain::ALL {
        assert_eq!(journal::frontier(db, domain).unwrap(), oracle_frontier(db, domain));
        for limit in [0, 1, 17, 256, 300] {
            assert_eq!(journal::pending(db, domain, limit).unwrap(), oracle_pending(db, domain, limit));
            assert_eq!(journal::ready(db, auth, domain, limit).unwrap(), oracle_pending(db, domain, limit));
        }
    }
}
#[test]
fn randomized_receive_apply_projections_match_scan_oracles() {
    let (_dir, mut db) = database();
    let (auth, _) = authority(0);
    domains::offer_defaults(&db, &auth, 0).unwrap();
    let mut sources: Vec<_> = (1..4).map(|i| { let (dir, db) = database(); let (auth, key) = authority(i); (dir, db, auth, key) }).collect();
    let mut rng = 123456789_u64;
    for step in 0..180 {
        rng ^= rng << 13; rng ^= rng >> 7; rng ^= rng << 17;
        let i = (rng % 3) as usize;
        let (_, source, author, key) = &mut sources[i];
        append(source, author, key, json!(step + 1));
        let page = exchange::page(source, author, "author0", &journal::frontiers(&db).unwrap(), &exchange::author_offers(&db, &auth, &author.local_author).unwrap()).unwrap();
        journal::receive(&mut db, &auth, &author.local_author, &page, 2).unwrap();
        if rng & 3 == 0 {
            let ids = journal::pending(&db, Domain::Policy, (rng % 19) as usize).unwrap();
            journal::apply_batch(&mut db, &auth, &ids, |_, _| Ok(())).unwrap();
        }
        check(&db, &auth);
        if step % 11 == 0 {
            let known = Domain::ALL.into_iter().map(|d| (d, Frontier::new())).collect();
            let accepted = exchange::author_offers(&db, &auth, "author1").unwrap();
            assert_eq!(exchange::page(&db, &auth, "author1", &known, &accepted).unwrap(), oracle_page(&db, &auth, "author1", &known, &accepted));
        }
    }
    let pending = journal::pending(&db, Domain::Policy, 256).unwrap();
    for id in pending.iter().take(10) {
        let expected: Vec<_> = pending.iter().skip_while(|p| *p != id).skip(1).cloned().collect();
        assert_eq!(journal::ready_after(&db, &auth, Domain::Policy, 256, Some(id)).unwrap(), expected);
    }
}
#[test]
fn page_matches_rowid_oracle_at_count_byte_and_author_boundaries() {
    let (_dir, mut db) = database();
    let (auth, _) = authority(0);
    domains::offer_defaults(&db, &auth, 0).unwrap();
    for i in 0..4 {
        let (author, key) = authority(i);
        for n in 0..280 { append(&mut db, &author, &key, if i != 0 && n % 13 == 0 { json!("x".repeat(60_000)) } else { json!(n + 1) }); }
    }
    let accepted = exchange::author_offers(&db, &auth, "author1").unwrap();
    let empty = Domain::ALL.into_iter().map(|d| (d, Frontier::new())).collect();
    assert_eq!(exchange::page(&db, &auth, "author1", &empty, &accepted).unwrap().operations.len(), exchange::MAX_PAGE_OPS);
    for seq in [0, 1, 100, 279, 280] {
        let known = Domain::ALL.into_iter().map(|d| (d, if d == Domain::Policy && seq > 0 { (0..4).map(|i| (format!("author{i}"), seq)).collect() } else { BTreeMap::new() })).collect();
        for omit in [false, true] {
            let mut accepted = accepted.clone();
            if omit { accepted.insert(Domain::Policy, BTreeSet::from(["author0".into(), "author1".into()])); }
            assert_eq!(exchange::page(&db, &auth, "author1", &known, &accepted).unwrap(), oracle_page(&db, &auth, "author1", &known, &accepted));
        }
    }
    domains::set_grant(&db, &auth, "author2", Domain::Policy, false, 4).unwrap();
    let known = Domain::ALL.into_iter().map(|d| (d, Frontier::new())).collect();
    assert_eq!(exchange::page(&db, &auth, "author1", &known, &accepted).unwrap(), oracle_page(&db, &auth, "author1", &known, &accepted));
}
#[tokio::test]
async fn no_op_receive_does_not_publish_store_revision() {
    let dir = tempfile::tempdir().unwrap();
    let store = GatewayStore::open(dir.path()).unwrap();
    let (auth, _) = authority(0);
    let peer = authority(1).0;
    let auth_copy = auth.clone();
    let envelope = store.write(move |db| {
        domains::offer_defaults(db, &auth_copy, 0).unwrap();
        domains::offer_defaults(db, &peer, 0).unwrap();
        append(db, &auth_copy, &authority(0).1, json!(1));
        Ok(exchange::page(db, &peer, "author0", &BTreeMap::new(), &BTreeMap::new()).unwrap())
    }).await.unwrap();
    assert!(!envelope.frontier[&Domain::Policy].is_empty());
    let init = envelope.clone(); let init_auth = auth.clone();
    store.write(move |db| { journal::receive(db, &init_auth, "author1", &init, 1).unwrap(); Ok(()) }).await.unwrap();
    let before = store.revision();
    store.write(move |db| { let changes = db.total_changes(); journal::receive(db, &auth, "author1", &envelope, 2).unwrap(); assert_eq!(db.total_changes(), changes); Ok(()) }).await.unwrap();
    assert_eq!(store.revision(), before);
}

thread_local! {
    static SQL_WORK: std::cell::Cell<(usize, usize, usize)> = const { std::cell::Cell::new((0, 0, 0)) };
}
fn count_sql(event: rusqlite::trace::TraceEvent<'_>) {
    if let rusqlite::trace::TraceEvent::Profile(statement, _) = event {
        SQL_WORK.with(|work| {
            let (statements, writes, scans) = work.get();
            let sql = statement.sql();
            let writes = writes + usize::from(sql.starts_with("INSERT") || sql.starts_with("UPDATE") || sql.starts_with("DELETE"));
            work.set((statements + 1, writes, scans + statement.get_status(rusqlite::StatementStatus::FullscanStep) as usize));
        });
    }
}

#[test]
fn empty_receive_executes_only_bounded_head_reads() {
    let (_dir, mut db) = database();
    let (auth, _) = authority(0);
    let (peer, _) = authority(1);
    domains::offer_defaults(&db, &auth, 0).unwrap();
    domains::offer_defaults(&db, &peer, 0).unwrap();
    append(&mut db, &auth, &authority(0).1, json!(1));
    let envelope = exchange::page(&db, &peer, "author0", &BTreeMap::new(), &BTreeMap::new()).unwrap();
    journal::receive(&mut db, &auth, "author1", &envelope, 1).unwrap();
    db.trace_v2(rusqlite::trace::TraceEventCodes::SQLITE_TRACE_PROFILE, Some(count_sql));
    // Retain the former empty-receive SQL as an independent work oracle:
    // equal durable state is not enough if ignored writes still hit the writer.
    SQL_WORK.with(|work| work.set((0, 0, 0)));
    let before_reference = db.total_changes();
    let tx = db.transaction().unwrap();
    for member in auth.members.keys() {
        for domain in [Domain::Policy, Domain::Usage, Domain::Secrets] {
            tx.execute("INSERT OR IGNORE INTO replica_domain_grants(peer,domain,granted_ms,revoked_ms) VALUES (?1,?2,?3,NULL)", params![member, domain.as_str(), 2]).unwrap();
        }
    }
    let mut offered = Vec::new();
    for (domain, frontier) in &envelope.frontier {
        if !domains::has_grant(&tx, "author1", *domain).unwrap() { continue; }
        offered.push(domain.as_str());
        tx.execute("INSERT INTO replica_peer_domains(peer,domain,authors_json) VALUES (?1,?2,?3) ON CONFLICT(peer,domain) DO UPDATE SET authors_json=excluded.authors_json WHERE authors_json<>excluded.authors_json", params!["author1", domain.as_str(), serde_json::to_string(&envelope.authors[domain]).unwrap()]).unwrap();
        for (author, seq) in frontier {
            tx.execute("INSERT INTO replica_frontier(peer,domain,author,max_seq) VALUES (?1,?2,?3,?4) ON CONFLICT(peer,domain,author) DO UPDATE SET max_seq=excluded.max_seq WHERE excluded.max_seq>max_seq", params!["author1", domain.as_str(), author, seq]).unwrap();
        }
    }
    tx.execute("DELETE FROM replica_peer_domains WHERE peer=?1 AND domain NOT IN (SELECT value FROM json_each(?2))", params!["author1", serde_json::to_string(&offered).unwrap()]).unwrap();
    tx.commit().unwrap();
    assert_eq!(db.total_changes(), before_reference);
    let baseline = SQL_WORK.with(std::cell::Cell::get);
    assert!(baseline.1 > 0, "reference must expose the old no-op write work");
    eprintln!("empty receive old SQL reference: statements={}, writes={}, fullscan_steps={}", baseline.0, baseline.1, baseline.2);
    SQL_WORK.with(|work| work.set((0, 0, 0)));
    let changes = db.total_changes();
    assert_eq!(journal::receive(&mut db, &auth, "author1", &envelope, 2).unwrap(), 0);
    let counts = SQL_WORK.with(std::cell::Cell::get);
    eprintln!("empty receive SQL: statements={}, writes={}, fullscan_steps={}", counts.0, counts.1, counts.2);
    assert!(counts.0 <= 32, "only bounded member/receipt head reads: {counts:?}");
    assert_eq!((counts.1, counts.2), (0, 0));
    assert_eq!(db.total_changes(), changes);
    // Positive control: the same observer must see real writes and scans.
    SQL_WORK.with(|work| work.set((0, 0, 0)));
    db.execute("UPDATE replica_input_revision SET journal=journal+1 WHERE singleton=1", []).unwrap();
    db.query_row("SELECT COUNT(*) FROM replica_domain_grants WHERE revoked_ms IS NULL", [], |row| row.get::<_, usize>(0)).unwrap();
    let counts = SQL_WORK.with(std::cell::Cell::get);
    assert!(counts.1 > 0 && counts.2 > 0, "counter positive control: {counts:?}");
}

#[tokio::test]
async fn replica_inputs_follow_commits_not_receipts_or_rollbacks() {
    let dir = tempfile::tempdir().unwrap();
    let store = GatewayStore::open(dir.path()).unwrap();
    let before = store.replica_inputs().unwrap();
    store.write(|db| {
        let tx = db.transaction().unwrap();
        tx.execute("INSERT INTO replica_domain_grants VALUES('peer','gateway.usage',0,NULL)", []).unwrap();
        tx.rollback().unwrap();
        Ok(())
    }).await.unwrap();
    assert_eq!(store.replica_inputs().unwrap(), before);
    store.write(|db| {
        db.execute("INSERT INTO replica_frontier VALUES('peer','gateway.usage','author',1)", []).unwrap();
        Ok(())
    }).await.unwrap();
    assert_eq!(store.replica_inputs().unwrap(), before);
    store.write(|db| {
        db.execute("INSERT INTO replica_domain_grants VALUES('peer','gateway.usage',0,NULL)", []).unwrap();
        Ok(())
    }).await.unwrap();
    let after = store.replica_inputs().unwrap();
    assert_eq!(after.grants, before.grants + 1);
    assert_eq!(after.journal, before.journal);
    assert_eq!(after.secrets, before.secrets);
    assert_eq!(after.telemetry, before.telemetry);
}

#[tokio::test]
async fn replica_inputs_reload_failure_poisoning_recovers() {
    let dir = tempfile::tempdir().unwrap();
    let store = GatewayStore::open(dir.path()).unwrap();
    let before = store.replica_inputs().unwrap();
    store.write(|db| {
        db.execute("UPDATE replica_input_revision SET journal='invalid-counter' WHERE singleton=1", []).unwrap();
        Ok(())
    }).await.unwrap();
    assert!(store.replica_inputs().is_err(), "failed reload must not expose the old gate inputs");
    store.write(|_| Ok(())).await.unwrap();
    assert!(store.replica_inputs().is_err(), "an unsuccessful retry remains poisoned");
    store.write(move |db| {
        db.execute("UPDATE replica_input_revision SET journal=?1 WHERE singleton=1", [before.journal + 1]).unwrap();
        Ok(())
    }).await.unwrap();
    assert_eq!(store.replica_inputs().unwrap().journal, before.journal + 1);
}

#[test]
fn nonempty_receive_defers_validation_to_the_writer() {
    let (_dir, mut db) = database();
    let (auth, _) = authority(0);
    let (peer, key) = authority(1);
    let operation = append(&mut db, &peer, &key, json!(1));
    let envelope = Envelope { protocol: 99, group: "fleet".into(), sender: "author1".into(),
        frontier: BTreeMap::new(), authors: BTreeMap::new(), operations: vec![operation], more: false };
    let before = db.total_changes();
    assert!(journal::receive_needed(&db, &auth, "author1", &envelope).unwrap(), "the probe must defer non-empty validation");
    assert!(journal::receive(&mut db, &auth, "author1", &envelope, 0).is_err(), "the writer still rejects the invalid envelope");
    assert_eq!(db.total_changes(), before);
}

#[test]
fn count_limit_never_decodes_the_lookahead_payload() {
    let (_dir, mut db) = database();
    let (auth, key) = authority(0);
    for n in 0..=exchange::MAX_PAGE_OPS { append(&mut db, &auth, &key, json!(n + 1)); }
    db.execute("UPDATE replica_ops SET payload_json='invalid-json' WHERE author=?1 AND seq=?2", params![auth.local_author, exchange::MAX_PAGE_OPS + 1]).unwrap();
    let known = Domain::ALL.into_iter().map(|domain| (domain, Frontier::new())).collect();
    let accepted = exchange::author_offers(&db, &auth, "author1").unwrap();
    let page = exchange::page(&db, &auth, "author1", &known, &accepted).unwrap();
    assert_eq!(page.operations.len(), exchange::MAX_PAGE_OPS);
    assert!(page.more);
}
#[test]
fn apply_batch_preserves_prior_success_and_rolls_back_failed_projection() {
    let (_dir, mut db) = database(); let (auth, key) = authority(0);
    let first = append(&mut db, &auth, &key, json!(1)); let second = append(&mut db, &auth, &key, json!(2));
    db.execute_batch("CREATE TABLE consumer(seq INTEGER)").unwrap();
    let result = journal::apply_batch(&mut db, &auth, &[first.id.clone(), second.id.clone()], |tx, op| {
        tx.execute("INSERT INTO consumer VALUES(?1)", [op.id.seq]).unwrap();
        if op.id == second.id { Err(ReplicaError::Invalid) } else { Ok(()) }
    });
    assert!(result.is_err());
    assert_eq!(db.query_row("SELECT COUNT(*) FROM consumer", [], |r| r.get::<_, i64>(0)).unwrap(), 1);
    assert_eq!(journal::pending(&db, Domain::Policy, 256).unwrap(), vec![second.id]);
}
#[test]
fn measure_up_to_date_peer_75000_operations() {
    let (_dir, mut db) = database();
    let tx = db.transaction().unwrap();
    tx.execute_batch("WITH RECURSIVE n(x) AS (VALUES(1) UNION ALL SELECT x+1 FROM n WHERE x<75000) INSERT INTO replica_ops(author,seq,group_id,domain,key,payload_json,context_json,signature,received_ms) SELECT 'author0',x,'fleet','gateway.usage',CAST(x AS TEXT),json_object('data',hex(zeroblob(512))),'{}','',0 FROM n; INSERT INTO replica_applied SELECT domain,author,seq FROM replica_ops;").unwrap();
    tx.commit().unwrap();
    let old = ["SELECT author,MAX(seq) FROM replica_ops WHERE domain='gateway.usage' GROUP BY author", "SELECT o.rowid FROM replica_ops o LEFT JOIN json_each('{\"author0\":75000}') k ON k.key=o.author WHERE o.domain='gateway.usage' AND o.seq>COALESCE(k.value,0) ORDER BY o.rowid", "SELECT o.author,o.seq FROM replica_ops o WHERE o.domain='gateway.usage' AND NOT EXISTS(SELECT 1 FROM replica_applied a WHERE a.domain=o.domain AND a.author=o.author AND a.seq=o.seq) ORDER BY o.rowid LIMIT 256"];
    let new = ["SELECT author,max_seq FROM replica_heads WHERE domain='gateway.usage'", "SELECT rowid FROM replica_ops INDEXED BY replica_ops_domain WHERE domain='gateway.usage' AND author='author0' AND seq>75000 ORDER BY seq LIMIT 257", "SELECT author,seq FROM replica_pending WHERE domain='gateway.usage' ORDER BY op_rowid LIMIT 256"];
    fn measure(db: &Connection, queries: &[&str]) -> (u128, i32) {
        let start = Instant::now(); let mut steps = 0;
        for _ in 0..20 { for sql in queries {
            let mut stmt = db.prepare(sql).unwrap(); { let mut rows = stmt.query([]).unwrap(); while rows.next().unwrap().is_some() {} }
            steps += stmt.get_status(rusqlite::StatementStatus::VmStep);
        }}
        (start.elapsed().as_micros() / 20, steps / 20)
    }
    let exchange_before = measure(&db, &old[..2]); let exchange_after = measure(&db, &new[..2]);
    eprintln!("up-to-date 75000-op exchange frontier/page SQL: before {}us/{} VM steps, after {}us/{} VM steps; old history rows visited 150000, new history rows visited 0, heads rows 1", exchange_before.0, exchange_before.1, exchange_after.0, exchange_after.1);
    let before = measure(&db, &old); let after = measure(&db, &new);
    eprintln!("up-to-date 75000-op peer: before {}us/{} VM steps, after {}us/{} VM steps; old history rows visited 225000, new history rows visited 0, heads rows 1", before.0, before.1, after.0, after.1);
    assert!(after.1 * 100 < before.1);
}

const OLD_FRESHNESS: &str = "SELECT author,MAX(received_ms) FROM (SELECT o.author,o.received_ms FROM replica_ops o JOIN (SELECT author,MAX(seq) seq FROM replica_applied WHERE domain='gateway.usage' GROUP BY author) f ON f.author=o.author AND f.seq=o.seq WHERE o.domain='gateway.usage' UNION ALL SELECT author,received_ms FROM replica_usage_bases) WHERE author!=?1 GROUP BY author ORDER BY author";
const NEW_FRESHNESS: &str = "SELECT author,MAX(received_ms) FROM (SELECT author,received_ms FROM replica_usage_frontier UNION ALL SELECT author,received_ms FROM replica_usage_bases) WHERE author!=?1 GROUP BY author ORDER BY author";
fn freshness_rows(db: &Connection, sql: &str) -> (Vec<(String, i64)>, i32) {
    let mut stmt = db.prepare(sql).unwrap();
    let rows = stmt.query_map(["local"], |r| Ok((r.get(0)?, r.get(1)?))).unwrap().collect::<rusqlite::Result<_>>().unwrap();
    (rows, stmt.get_status(rusqlite::StatementStatus::VmStep))
}
fn source_freshness(db: &Connection) -> Vec<(String, i64)> {
    use noli_gateway::ledger::aggregate::UsageSource;
    noli_gateway::replica::usage::FleetUsageSource::new("local").freshness(db).unwrap()
}

// Rule 5/11: usage freshness runs on every usage RPC. The applied frontier
// projection equals the former full-history query through applies, out-of-order
// applies, compaction and op deletion, and costs O(authors), not O(history).
#[test]
fn usage_freshness_projection_matches_history_and_is_o_authors() {
    let (_dir, mut db) = database();
    let tx = db.transaction().unwrap();
    tx.execute_batch("WITH RECURSIVE n(x) AS (VALUES(1) UNION ALL SELECT x+1 FROM n WHERE x<20000) INSERT INTO replica_ops(author,seq,group_id,domain,key,payload_json,context_json,signature,received_ms) SELECT 'author'||(x%4),x,'fleet','gateway.usage',CAST(x AS TEXT),'{}','{}','',x*10 FROM n; INSERT INTO replica_applied SELECT domain,author,seq FROM replica_ops WHERE seq<=19000;").unwrap();
    tx.execute("INSERT INTO replica_ops(author,seq,group_id,domain,key,payload_json,context_json,signature,received_ms) VALUES('local',1,'fleet','gateway.usage','l','{}','{}','',7)", []).unwrap();
    tx.execute("INSERT INTO replica_applied VALUES('gateway.usage','local',1)", []).unwrap();
    tx.commit().unwrap();
    let (old, old_steps) = freshness_rows(&db, OLD_FRESHNESS);
    let (new, new_steps) = freshness_rows(&db, NEW_FRESHNESS);
    assert_eq!(new, old);
    assert_eq!(source_freshness(&db), old);
    eprintln!("usage freshness over 20000 applied ops: before {old_steps} VM steps, after {new_steps}");
    assert!(new_steps * 100 < old_steps, "freshness must not visit applied history");
    let plan: Vec<String> = db.prepare(&format!("EXPLAIN QUERY PLAN {NEW_FRESHNESS}")).unwrap()
        .query_map(["local"], |r| r.get(3)).unwrap().collect::<rusqlite::Result<_>>().unwrap();
    assert!(plan.iter().all(|step| !step.contains("replica_applied") && !step.contains("replica_ops")), "{plan:?}");

    // Foreign keys forbid removing an applied op; exercise that edge anyway.
    db.pragma_update(None, "foreign_keys", false).unwrap();
    let mut random = 0x853c_49e6_u64;
    let mut next_seq = 20_001;
    for _ in 0..200 {
        random = random.wrapping_mul(6364136223846793005).wrapping_add(1);
        let author = format!("author{}", random % 5);
        match random % 5 {
            0 | 1 => {
                // Out-of-order applies: an older pending op, or a fresh one.
                let seq: i64 = if random.is_multiple_of(3) { (random % 20_000) as i64 + 1 } else { next_seq += 1; next_seq };
                db.execute("INSERT OR IGNORE INTO replica_ops(author,seq,group_id,domain,key,payload_json,context_json,signature,received_ms) VALUES(?1,?2,'fleet','gateway.usage',?2,'{}','{}','',?3)", params![author, seq, (random % 1_000_000) as i64]).unwrap();
                db.execute("INSERT OR IGNORE INTO replica_applied SELECT domain,author,seq FROM replica_ops WHERE author=?1 AND seq=?2", params![author, seq]).unwrap();
            }
            2 => {
                // Compaction drops applied rows and their ops through a checkpoint.
                let through = (random % 22_000) as i64;
                let tx = db.transaction().unwrap();
                tx.execute("DELETE FROM replica_applied WHERE domain='gateway.usage' AND author=?1 AND seq<=?2", params![author, through]).unwrap();
                tx.execute("DELETE FROM replica_ops WHERE domain='gateway.usage' AND author=?1 AND seq<=?2", params![author, through]).unwrap();
                tx.execute("INSERT INTO replica_usage_bases(author,group_id,through_seq,received_ms) VALUES(?1,'fleet',?2,?3) ON CONFLICT(author) DO UPDATE SET through_seq=excluded.through_seq,received_ms=MAX(received_ms,excluded.received_ms) WHERE excluded.through_seq>through_seq", params![author, through, (random % 500_000) as i64]).unwrap();
                tx.commit().unwrap();
            }
            3 => {
                // An applied head whose op was removed leaves no frontier row.
                db.execute("DELETE FROM replica_ops WHERE domain='gateway.usage' AND author=?1 AND seq=(SELECT MAX(seq) FROM replica_applied WHERE domain='gateway.usage' AND author=?1) AND NOT EXISTS(SELECT 1 FROM fleet_attempts WHERE op_author=?1)", [&author]).unwrap();
            }
            _ => {
                db.execute("DELETE FROM replica_applied WHERE domain='gateway.usage' AND author=?1 AND seq=(SELECT MAX(seq) FROM replica_applied WHERE domain='gateway.usage' AND author=?1)", [&author]).unwrap();
            }
        }
        assert_eq!(freshness_rows(&db, NEW_FRESHNESS).0, freshness_rows(&db, OLD_FRESHNESS).0);
    }
}

