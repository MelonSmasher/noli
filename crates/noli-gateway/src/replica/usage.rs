//! Closed, append-only ledger snapshots. Cost and counter provenance cross the
//! wire unchanged; neither publication nor ingestion consults a pricing feed.
use std::collections::BTreeMap;

use ed25519_dalek::SigningKey;
use rusqlite::{Connection, OptionalExtension, Transaction, params};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use super::{Authority, Domain, Operation, ReplicaError, Result, UsageValue, journal};
use crate::canonical::UsageReport;
use crate::ledger::{AttemptStatus, CostKind, RequestStatus, aggregate as core};
use crate::pricing::normalize::AccountingReport;
use crate::store::StoreError;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Attribution {
    /// IDs below belong to this machine, not to the receiving machine.
    pub machine: String,
    pub project: Option<String>,
    pub fleet_project: Option<String>,
    pub thread: Option<String>,
    pub task: Option<String>,
    pub component: Option<String>,
}

/// No caller token, credential, channel, headers, prompt or provider JSON bag.
///
/// Secret material cannot become a serializable replicated domain field:
/// ```compile_fail
/// #[derive(serde::Serialize, schemars::JsonSchema)]
/// struct InvalidReplicatedRecord { credential: noli_gateway::auth::SecretMaterial }
/// ```
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct UsageRecord {
    pub request_id: String,
    pub n: u32,
    pub created_ms: i64,
    pub started_ms: i64,
    pub finished_ms: i64,
    pub caller: Attribution,
    pub account_id: String,
    pub account_label: String,
    pub provider: String,
    pub model: String,
    pub status: AttemptStatus,
    /// Actual upstream status, never a fabricated gateway timeout status.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub http_status: Option<u16>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub failure: Option<crate::ledger::AttemptFailure>,
    pub usage: UsageReport,
    pub accounting: Option<AccountingReport>,
    pub latency_ms: Option<u32>,
    pub ttft_ms: Option<u32>,
    pub cost_micros: Option<u64>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub cost_partial: bool,
    pub cost_kind: CostKind,
    pub price_card_id: Option<String>,
    /// The upstream response id (OMP `responseId`), so the caller's machine
    /// can join per-message usage for a turn another machine served.
    /// Omitted when absent, keeping earlier records byte-identical.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub response_id: Option<String>,
}

impl UsageRecord {
    pub fn validate(&self) -> Result<()> {
        if self.status == AttemptStatus::Open
            || self.n == 0
            || !super::ops::identifier(&self.request_id)
            || !super::ops::identifier(&self.caller.machine)
            || self.response_id.as_ref().is_some_and(|id| {
                id.is_empty() || id.len() > 256 || id.chars().any(char::is_control)
            })
        {
            return Err(ReplicaError::Invalid);
        }
        Ok(())
    }

    pub(crate) fn totals(&self) -> core::Totals {
        core::attempt_totals(
            self.status != AttemptStatus::Succeeded,
            &self.usage,
            self.accounting.as_ref(),
            self.cost_micros,
            self.cost_partial,
            self.cost_kind,
            self.ttft_ms,
            self.latency_ms,
        )
    }
}

/// Request finalization can happen after its last immutable attempt was published.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct RequestRecord {
    pub created_ms: i64,
    pub finished_ms: i64,
    pub caller: Attribution,
    pub model: String,
    pub status: RequestStatus,
    pub attempts: u32,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct RequestValue {
    pub origin: String,
    pub request_id: String,
    pub record: RequestRecord,
}

// A short-lived decoded record, never stored as a heterogeneous collection.
// Boxing would allocate on every attempt validation/ingestion.
#[allow(clippy::large_enum_variant)]
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(untagged)]
pub enum UsageEvent {
    Attempt(UsageValue),
    Request(RequestValue),
}

pub fn validate_operation(op: &Operation) -> Result<UsageEvent> {
    let event = UsageEvent::deserialize(&op.payload)?;
    if op.domain != Domain::Usage {
        return Err(ReplicaError::Invalid);
    }
    match &event {
        UsageEvent::Attempt(value) => {
            if value.origin != op.id.author
                || value.attempt_id != op.key
                || !super::ops::identifier(&value.attempt_id)
            {
                return Err(ReplicaError::Invalid);
            }
            value.record.validate()?;
        }
        UsageEvent::Request(value) => {
            if value.origin != op.id.author
                || op.key != format!("request:{}", value.request_id)
                || !super::ops::identifier(&value.request_id)
                || !super::ops::identifier(&value.record.caller.machine)
                || value.record.status == RequestStatus::Open
            {
                return Err(ReplicaError::Invalid);
            }
        }
    }
    Ok(event)
}

/// Called only inside apply_with's transaction: the row and receipt commit together.
pub fn apply(tx: &Transaction<'_>, op: &Operation) -> Result<()> {
    let (request, changed) = match validate_operation(op)? {
        UsageEvent::Attempt(value) => {
            let compacted: bool = tx.query_row(
                "SELECT EXISTS(SELECT 1 FROM fleet_requests WHERE origin=?1 AND request_id=?2 AND compacted=1)",
                params![value.origin, value.record.request_id], |row| row.get(0),
            )?;
            if compacted {
                return Ok(());
            }
            let old: Option<String> = tx
                .query_row(
                    "SELECT payload_json FROM fleet_attempt_records WHERE origin=?1 AND attempt_id=?2",
                    params![value.origin, value.attempt_id],
                    |row| row.get(0),
                )
                .optional()?;
            if let Some(old) = old && serde_json::from_str::<UsageRecord>(&old)? != value.record {
                return Err(ReplicaError::Equivocation);
            }
            let changed = tx.execute(
                "INSERT OR IGNORE INTO fleet_attempts(origin,attempt_id,op_author,op_seq,usage_created_ms,usage_thread,usage_caller,usage_request_id,usage_response_id,usage_component) VALUES (?1,?2,?1,?3,?4,?5,?6,?7,?8,?9)",
                params![value.origin, value.attempt_id, i64::try_from(op.id.seq).map_err(|_|ReplicaError::Invalid)?, value.record.created_ms, value.record.caller.thread, value.record.caller.machine, value.record.request_id, value.record.response_id, value.record.caller.component],
            )?;
            let priced = crate::pricing::reprice::incoming(tx, &value.origin, &value.attempt_id, &value.record)
                .map_err(|_| ReplicaError::Invalid)?;
            (value.record.request_id, changed + usize::from(priced))
        }
        UsageEvent::Request(value) => {
            let changed = tx.execute(
                "INSERT INTO fleet_requests(origin,request_id,seq,op_author,op_seq,usage_created_ms,usage_thread,usage_caller,usage_finished_ms,usage_attempts,usage_component) VALUES (?1,?2,?3,?1,?3,?4,?5,?6,?7,?8,?9) ON CONFLICT(origin,request_id) DO UPDATE SET seq=excluded.seq,payload_json=NULL,op_author=CASE WHEN fleet_requests.compacted=0 THEN excluded.op_author END,op_seq=CASE WHEN fleet_requests.compacted=0 THEN excluded.op_seq END,usage_created_ms=CASE WHEN fleet_requests.compacted=0 THEN excluded.usage_created_ms END,usage_thread=CASE WHEN fleet_requests.compacted=0 THEN excluded.usage_thread END,usage_caller=CASE WHEN fleet_requests.compacted=0 THEN excluded.usage_caller END,usage_finished_ms=CASE WHEN fleet_requests.compacted=0 THEN excluded.usage_finished_ms END,usage_attempts=CASE WHEN fleet_requests.compacted=0 THEN excluded.usage_attempts END,usage_component=CASE WHEN fleet_requests.compacted=0 THEN excluded.usage_component END WHERE excluded.seq>fleet_requests.seq",
                params![value.origin, value.request_id, i64::try_from(op.id.seq).map_err(|_|ReplicaError::Invalid)?, value.record.created_ms, value.record.caller.thread, value.record.caller.machine, value.record.finished_ms, value.record.attempts, value.record.caller.component],
            )?;
            (value.request_id, changed)
        }
    };
    if changed != 0 {
        core::refresh_caller_request(tx, &request).map_err(|_| ReplicaError::Invalid)?;
        // WITHOUT ROWID fleet tables do not invoke SQLite's update hook. Even
        // another caller's usage changes overview/freshness, not just live totals.
        tx.execute(
            "UPDATE usage_projection_meta SET revision=revision+1 WHERE singleton=1",
            [],
        )?;
    }
    Ok(())
}

fn store_error(_: impl std::fmt::Display) -> StoreError {
    StoreError::Corrupt("Invalid fleet usage storage.".into())
}
fn duration(end: Option<i64>, start: i64) -> Option<u32> {
    end.and_then(|end| end.checked_sub(start))
        .and_then(|v| v.try_into().ok())
}

/// A strict allowlist over the ledger, intentionally not a serialization of its
/// caller/channel/provider request objects. Reads the pinned cost, never computes it.
fn snapshot(conn: &Connection, attempt: &str) -> std::result::Result<UsageRecord, StoreError> {
    let mut stmt = conn.prepare("SELECT r.id,r.origin_machine,r.project_id,r.fleet_project_id,r.thread_id,r.task_id,r.component,r.created_ms,a.n,a.account_id,COALESCE(ac.label,'Removed account'),a.provider,a.upstream_model,a.status,a.started_ms,a.first_byte_ms,a.finished_ms,a.input,a.input_quality,a.output,a.output_quality,a.cache_read,a.cache_read_quality,a.cache_write,a.cache_write_quality,a.cache_write_5m,a.cache_write_5m_quality,a.cache_write_1h,a.cache_write_1h_quality,a.reasoning,a.reasoning_quality,a.images,a.images_quality,a.web_search_calls,a.web_search_calls_quality,a.accounting_json,a.cost_micros,a.cost_kind,a.price_card_id,r.caller_kind,a.upstream_response_id,a.http_status,a.failure_json,a.cost_partial FROM attempts a JOIN requests r ON r.id=a.request_id LEFT JOIN accounts ac ON ac.id=a.account_id WHERE a.id=?1 AND a.status!='open'").map_err(store_error)?;
    let mut rows = stmt.query([attempt]).map_err(store_error)?;
    let row = rows
        .next()
        .map_err(store_error)?
        .ok_or(StoreError::NotFound)?;
    let component: Option<String> = row.get(6).map_err(store_error)?;
    let component = component.map(
        |v| match serde_json::from_str::<crate::caller::Component>(&v) {
            Ok(crate::caller::Component::ThreadTitle) => "thread_title".into(),
            Ok(crate::caller::Component::CommitMessage) => "commit_message".into(),
            Ok(crate::caller::Component::Other(s)) => s,
            Err(_) => v,
        },
    );
    let started = row.get(14).map_err(store_error)?;
    let finished = row.get(16).map_err(store_error)?;
    let provider: String = row.get(11).map_err(store_error)?;
    let status: String = row.get(13).map_err(store_error)?;
    let kind: String = row.get(37).map_err(store_error)?;
    let caller_json: String = row.get(39).map_err(store_error)?;
    let caller: crate::caller::CallerKind =
        serde_json::from_str(&caller_json).map_err(store_error)?;
    let mut machine = row.get(1).map_err(store_error)?;
    let mut caller = &caller;
    while let crate::caller::CallerKind::Remote { origin, .. } = caller {
        machine = origin.machine.to_string();
        caller = &origin.kind;
    }
    Ok(UsageRecord {
        request_id: row.get(0).map_err(store_error)?,
        n: row.get(8).map_err(store_error)?,
        created_ms: row.get(7).map_err(store_error)?,
        started_ms: started,
        finished_ms: finished,
        caller: Attribution {
            machine,
            project: row.get(2).map_err(store_error)?,
            fleet_project: row.get(3).map_err(store_error)?,
            thread: row.get(4).map_err(store_error)?,
            task: row.get(5).map_err(store_error)?,
            component,
        },
        account_id: row.get(9).map_err(store_error)?,
        account_label: row.get(10).map_err(store_error)?,
        provider: serde_json::from_str(&provider).unwrap_or(provider),
        model: row.get(12).map_err(store_error)?,
        status: serde_json::from_value(serde_json::Value::String(status)).map_err(store_error)?,
        usage: UsageReport {
            input: crate::ledger::store::read_count(row, 17)?,
            output: crate::ledger::store::read_count(row, 19)?,
            cache_read: crate::ledger::store::read_count(row, 21)?,
            cache_write: crate::ledger::store::read_count(row, 23)?,
            cache_write_5m: crate::ledger::store::read_count(row, 25)?,
            cache_write_1h: crate::ledger::store::read_count(row, 27)?,
            reasoning: crate::ledger::store::read_count(row, 29)?,
            images: crate::ledger::store::read_count(row, 31)?,
            web_search_calls: crate::ledger::store::read_count(row, 33)?,
        },
        accounting: row
            .get::<_, Option<String>>(35)
            .map_err(store_error)?
            .map(|v| serde_json::from_str(&v).map_err(store_error))
            .transpose()?,
        latency_ms: duration(Some(finished), started),
        ttft_ms: duration(row.get(15).map_err(store_error)?, started),
        cost_micros: row
            .get::<_, Option<i64>>(36)
            .map_err(store_error)?
            .map(u64::try_from)
            .transpose()
            .map_err(store_error)?,
        cost_partial: row.get(43).map_err(store_error)?,
        cost_kind: serde_json::from_value(serde_json::Value::String(kind)).map_err(store_error)?,
        price_card_id: row.get(38).map_err(store_error)?,
        response_id: row.get(40).map_err(store_error)?,
        http_status: row.get(41).map_err(store_error)?,
        failure: row.get::<_, Option<String>>(42).map_err(store_error)?
            .map(|json| serde_json::from_str(&json).map(crate::ledger::AttemptFailure::replicated).map_err(store_error)).transpose()?,
    })
}

/// Must run in the transaction that changes the attempt from Open to terminal.
pub(crate) fn enqueue(conn: &Connection, attempt: &str) -> std::result::Result<(), StoreError> {
    let payload = serde_json::to_string(&snapshot(conn, attempt)?).map_err(store_error)?;
    conn.execute("INSERT INTO usage_outbox(attempt_id,payload_json) VALUES (?1,?2) ON CONFLICT(attempt_id) DO UPDATE SET payload_json=COALESCE(usage_outbox.payload_json,excluded.payload_json)",params![attempt,payload]).map_err(store_error)?;
    Ok(())
}

fn request_snapshot(
    conn: &Connection,
    request: &str,
) -> std::result::Result<RequestRecord, StoreError> {
    let mut stmt = conn.prepare("SELECT created_ms,finished_ms,origin_machine,caller_kind,project_id,fleet_project_id,thread_id,task_id,component,COALESCE(resolved_model,requested_model),status FROM requests WHERE id=?1 AND status!='open'").map_err(store_error)?;
    let mut rows = stmt.query([request]).map_err(store_error)?;
    let row = rows
        .next()
        .map_err(store_error)?
        .ok_or(StoreError::NotFound)?;
    let caller_json: String = row.get(3).map_err(store_error)?;
    let caller: crate::caller::CallerKind =
        serde_json::from_str(&caller_json).map_err(store_error)?;
    let mut machine = row.get(2).map_err(store_error)?;
    let mut caller = &caller;
    while let crate::caller::CallerKind::Remote { origin, .. } = caller {
        machine = origin.machine.to_string();
        caller = &origin.kind;
    }
    let component: Option<String> = row.get(8).map_err(store_error)?;
    let component =
        component.map(
            |value| match serde_json::from_str::<crate::caller::Component>(&value) {
                Ok(crate::caller::Component::ThreadTitle) => "thread_title".into(),
                Ok(crate::caller::Component::CommitMessage) => "commit_message".into(),
                Ok(crate::caller::Component::Other(value)) => value,
                Err(_) => value,
            },
        );
    let status: String = row.get(10).map_err(store_error)?;
    Ok(RequestRecord {
        created_ms: row.get(0).map_err(store_error)?,
        finished_ms: row.get(1).map_err(store_error)?,
        caller: Attribution {
            machine,
            project: row.get(4).map_err(store_error)?,
            fleet_project: row.get(5).map_err(store_error)?,
            thread: row.get(6).map_err(store_error)?,
            task: row.get(7).map_err(store_error)?,
            component,
        },
        model: row.get(9).map_err(store_error)?,
        status: serde_json::from_value(serde_json::Value::String(status)).map_err(store_error)?,
        attempts: conn
            .query_row(
                "SELECT COUNT(*) FROM attempts WHERE request_id=?1",
                [request],
                |row| row.get(0),
            )
            .map_err(store_error)?,
    })
}

pub(crate) fn enqueue_request(
    conn: &Connection,
    request: &str,
) -> std::result::Result<(), StoreError> {
    let payload = serde_json::to_string(&request_snapshot(conn, request)?).map_err(store_error)?;
    conn.execute("INSERT INTO usage_request_outbox(request_id,payload_json) VALUES (?1,?2) ON CONFLICT(request_id) DO UPDATE SET payload_json=excluded.payload_json",params![request,payload]).map_err(store_error)?;
    Ok(())
}

/// Preserve pre-migration pending snapshots before retention deletes raw rows.
pub(crate) fn snapshot_request(
    conn: &Connection,
    request: &str,
) -> std::result::Result<(), StoreError> {
    let mut stmt = conn.prepare("SELECT o.attempt_id FROM usage_outbox o JOIN attempts a ON a.id=o.attempt_id WHERE a.request_id=?1 AND o.payload_json IS NULL").map_err(store_error)?;
    let ids = stmt
        .query_map([request], |r| r.get::<_, String>(0))
        .map_err(store_error)?
        .collect::<rusqlite::Result<Vec<_>>>()
        .map_err(store_error)?;
    for id in ids {
        enqueue(conn, &id)?;
    }
    let pending: bool = conn.query_row("SELECT EXISTS(SELECT 1 FROM usage_request_outbox WHERE request_id=?1 AND payload_json IS NULL)", [request], |row| row.get(0)).map_err(store_error)?;
    if pending {
        enqueue_request(conn, request)?;
    }
    Ok(())
}

/// Appends and removes one bounded outbox page atomically. A crash can neither
/// lose an event nor publish it twice, including when finalization was cancelled.
pub fn publish_pending(
    conn: &mut Connection,
    authority: &Authority,
    signer: &SigningKey,
    now_ms: i64,
) -> Result<usize> {
    // #90's standalone policy editor derives this temporary group without
    // authorizing fleet membership. Recheck under the caller's membership pin.
    if authority.group.strip_prefix("solo.") == Some(authority.local_author.as_str()) {
        return Ok(0);
    }
    let tx = conn.transaction()?;
    let rows = {
        let mut stmt = tx.prepare(
            "SELECT attempt_id,payload_json FROM usage_outbox ORDER BY attempt_id LIMIT ?1",
        )?;
        stmt.query_map([super::exchange::MAX_PAGE_OPS as i64], |row| {
            Ok((row.get::<_, String>(0)?, row.get::<_, Option<String>>(1)?))
        })?
        .collect::<rusqlite::Result<Vec<_>>>()?
    };
    for (id, payload) in &rows {
        let record = match payload {
            Some(payload) => serde_json::from_str(payload)?,
            None => snapshot(&tx, id).map_err(|_| ReplicaError::Invalid)?,
        };
        let value = UsageValue {
            origin: authority.local_author.clone(),
            attempt_id: id.clone(),
            record,
        };
        journal::append_in_transaction(
            &tx,
            authority,
            signer,
            Domain::Usage,
            id.clone(),
            serde_json::to_value(value)?,
            now_ms,
        )?;
        tx.execute("DELETE FROM usage_outbox WHERE attempt_id=?1", [id])?;
    }
    let request_rows = {
        let mut stmt = tx.prepare(
            "SELECT request_id,payload_json FROM usage_request_outbox ORDER BY request_id LIMIT ?1",
        )?;
        stmt.query_map(
            [(super::exchange::MAX_PAGE_OPS - rows.len()) as i64],
            |row| Ok((row.get::<_, String>(0)?, row.get::<_, Option<String>>(1)?)),
        )?
        .collect::<rusqlite::Result<Vec<_>>>()?
    };
    for (id, payload) in &request_rows {
        let record = match payload {
            Some(payload) => serde_json::from_str(payload)?,
            None => request_snapshot(&tx, id).map_err(|_| ReplicaError::Invalid)?,
        };
        let value = RequestValue {
            origin: authority.local_author.clone(),
            request_id: id.clone(),
            record,
        };
        journal::append_in_transaction(
            &tx,
            authority,
            signer,
            Domain::Usage,
            format!("request:{id}"),
            serde_json::to_value(value)?,
            now_ms,
        )?;
        tx.execute("DELETE FROM usage_request_outbox WHERE request_id=?1", [id])?;
    }
    tx.commit()?;
    Ok(rows.len() + request_rows.len())
}

#[derive(Debug)]
pub struct FleetUsageSource {
    local: String,
}
impl FleetUsageSource {
    pub fn new(local: impl Into<String>) -> Self {
        Self {
            local: local.into(),
        }
    }
}
impl core::UsageSource for FleetUsageSource {
    fn bundles(
        &self,
        conn: &Connection,
        query: &core::Query,
    ) -> std::result::Result<Vec<core::Bundle>, StoreError> {
        let mut bundles = self.requests(conn, query, None)?
            .into_iter()
            .map(|r| r.bundle)
            .collect::<Vec<_>>();
        bundles.extend(self.rollups(conn, query)?);
        Ok(bundles)
    }
    fn fleet_projection(&self) -> Option<&str> {
        Some(&self.local)
    }
    fn rollups(
        &self,
        conn: &Connection,
        query: &core::Query,
    ) -> std::result::Result<Vec<core::Bundle>, StoreError> {
        Ok(core::load_rollups(conn, query, true)?
            .into_iter()
            .filter(|bundle| bundle.dimensions.machine != self.local)
            .collect())
    }
    fn requests(
        &self,
        conn: &Connection,
        query: &core::Query,
        response_ids_json: Option<&str>,
    ) -> std::result::Result<Vec<core::RequestDetail>, StoreError> {
        load_requests(conn, query, Some(&self.local), None, response_ids_json)
    }
    fn freshness(&self, conn: &Connection) -> std::result::Result<Vec<(String, i64)>, StoreError> {
        // The durable applied frontier, not remote clocks or request timestamps.
        // replica_usage_frontier is maintained with replica_applied (0026), so
        // this reads one row per author, never the applied history.
        let mut stmt=conn.prepare("SELECT author,MAX(received_ms) FROM (SELECT author,received_ms FROM replica_usage_frontier UNION ALL SELECT author,received_ms FROM replica_usage_bases) WHERE author!=?1 GROUP BY author ORDER BY author").map_err(store_error)?;
        stmt.query_map([&self.local], |r| Ok((r.get(0)?, r.get(1)?)))
            .map_err(store_error)?
            .collect::<rusqlite::Result<_>>()
            .map_err(store_error)
    }
}

pub(crate) fn load_caller_request(
    conn: &Connection,
    local: &str,
    id: &str,
) -> std::result::Result<Vec<core::RequestDetail>, StoreError> {
    let query = core::Query {
        from_ms: i64::MIN,
        to_ms: i64::MAX,
        machines: core::Machines::Fleet,
        accounts: None,
        models: None,
        thread_id: None,
        component: None,
    };
    let mut rows = load_filtered(conn, &query, Some(local), None, None, Some((local, id)))?;
    rows.retain(|r| r.bundle.dimensions.caller_machine.as_deref().unwrap_or(&r.bundle.dimensions.machine) == local);
    Ok(rows)
}

pub(crate) fn load_requests(
    conn: &Connection,
    query: &core::Query,
    local: Option<&str>,
    only: Option<(&str, &str)>,
    response_ids_json: Option<&str>,
) -> std::result::Result<Vec<core::RequestDetail>, StoreError> {
    load_filtered(conn, query, local, only, response_ids_json, None)
}

fn fleet_sql(
    query: &core::Query,
    local: Option<&str>,
    only: Option<(&str, &str)>,
    response_ids_json: Option<&str>,
    caller_request: Option<(&str, &str)>,
    attempts: bool,
) -> (String, Vec<rusqlite::types::Value>) {
    let mut sql = if attempts {
        "SELECT origin,payload_json FROM fleet_priced_attempt_records AS fleet_attempts WHERE 1=1"
    } else {
        "SELECT origin,request_id,payload_json FROM fleet_request_records AS fleet_requests WHERE compacted=0"
    }
    .to_owned();
    let mut values = Vec::new();
    let mut filter = |predicate: &str, value: rusqlite::types::Value| {
        sql.push_str(" AND ");
        sql.push_str(predicate);
        values.push(value);
    };
    filter("usage_created_ms>=?", query.from_ms.into());
    filter("usage_created_ms<?", query.to_ms.into());
    if let Some(local) = local {
        filter("origin!=?", local.to_owned().into());
    }
    if let Some(thread) = &query.thread_id {
        filter("usage_thread=?", thread.clone().into());
    }
    if let Some(component) = &query.component {
        filter(
            "usage_component=?",
            component.clone().into(),
        );
    }
    if let Some((origin, request)) = only {
        filter("origin=?", origin.to_owned().into());
        filter(
            if attempts {
                "usage_request_id=?"
            } else {
                "request_id=?"
            },
            request.to_owned().into(),
        );
    }
    if let Some((caller, request)) = caller_request {
        // Select candidate requests by caller, then load their entire retry
        // history. Attribution comes from the first attempt, not a partial
        // caller-filtered set of attempts.
        filter(if attempts {
            "EXISTS(SELECT 1 FROM (SELECT origin,usage_request_id AS request_id,usage_caller AS caller FROM fleet_attempts UNION ALL SELECT origin,request_id,usage_caller AS caller FROM fleet_requests WHERE compacted=0) candidate WHERE candidate.origin=fleet_attempts.origin AND candidate.request_id=fleet_attempts.usage_request_id AND candidate.caller=?)"
        } else {
            "EXISTS(SELECT 1 FROM (SELECT origin,usage_request_id AS request_id,usage_caller AS caller FROM fleet_attempts UNION ALL SELECT origin,request_id,usage_caller AS caller FROM fleet_requests WHERE compacted=0) candidate WHERE candidate.origin=fleet_requests.origin AND candidate.request_id=fleet_requests.request_id AND candidate.caller=?)"
        }, caller.to_owned().into());
        filter(
            if attempts {
                "usage_request_id=?"
            } else {
                "request_id=?"
            },
            request.to_owned().into(),
        );
    }
    if let Some(ids) = response_ids_json {
        filter(
            "usage_response_id IN (SELECT value FROM json_each(?))",
            ids.to_owned().into(),
        );
    }
    (sql, values)
}

fn load_filtered(
    conn: &Connection,
    query: &core::Query,
    local: Option<&str>,
    only: Option<(&str, &str)>,
    response_ids_json: Option<&str>,
    caller_request: Option<(&str, &str)>,
) -> std::result::Result<Vec<core::RequestDetail>, StoreError> {
    let (sql, values) = fleet_sql(query, local, only, response_ids_json, caller_request, true);
    let mut stmt = conn.prepare(&sql).map_err(store_error)?;
    let rows = stmt
        .query_map(rusqlite::params_from_iter(values), |row| {
            Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?))
        })
        .map_err(store_error)?;
    let mut records = rows
        .map(|row| {
            let (origin, json) = row.map_err(store_error)?;
            Ok((
                origin,
                serde_json::from_str::<UsageRecord>(&json).map_err(store_error)?,
            ))
        })
        .collect::<std::result::Result<Vec<_>, StoreError>>()?;
    // Sort decoded records, not multi-kilobyte JSON payloads in SQLite temp files.
    records.sort_unstable_by(|(ao, a), (bo, b)| {
        (ao, &a.request_id, a.n).cmp(&(bo, &b.request_id, b.n))
    });
    let mut out: BTreeMap<(String, String), core::RequestDetail> = BTreeMap::new();
    for (origin, r) in records {
        let totals = r.totals();
        let request = out
            .entry((origin.clone(), r.request_id.clone()))
            .or_insert_with(|| core::RequestDetail {
                cursor: core::Cursor {
                    at_ms: r.created_ms,
                    machine_id: origin.clone(),
                    request_id: r.request_id.clone(),
                },
                bundle: core::Bundle {
                    at_ms: r.created_ms,
                    resolution: None,
                    dimensions: core::RequestDimensions {
                        machine: origin,
                        caller_machine: Some(r.caller.machine.clone()),
                        project: r.caller.project.clone(),
                        fleet_project: r.caller.fleet_project.clone(),
                        thread: r.caller.thread.clone(),
                        task: r.caller.task.clone(),
                        component: r.caller.component.clone(),
                    },
                    groups: vec![],
                },
                model: String::new(),
                status: String::new(),
                attempts: vec![],
            });
        request.model = r.model.clone();
        request.status = "open".into();
        request.bundle.groups.push(core::AttemptGroup {
            dimensions: core::AttemptDimensions {
                account: r.account_id,
                account_label: r.account_label.clone(),
                provider: r.provider,
                model: r.model,
            },
            totals,
        });
        request.attempts.push(core::AttemptDetail {
            account_label: r.account_label,
            status: serde_json::to_value(r.status)
                .map_err(store_error)?
                .as_str()
                .unwrap_or("interrupted")
                .into(),
            http_status: r.http_status,
            failure: r.failure,
            ttft_ms: r.ttft_ms,
            latency_ms: r.latency_ms,
            response_id: r.response_id,
        });
    }
    if response_ids_json.is_some() {
        // Message reads need only matching attempts, not every request's lifecycle record.
        for request in out.values_mut() {
            if let Some(last) = request.bundle.groups.last_mut() {
                last.totals.requests = 1;
            }
        }
        return Ok(out.into_values().collect());
    }
    let (sql, values) = fleet_sql(query, local, only, None, caller_request, false);
    let mut stmt = conn.prepare(&sql).map_err(store_error)?;
    let rows = stmt
        .query_map(rusqlite::params_from_iter(values), |row| {
            Ok((
                row.get::<_, String>(0)?,
                row.get::<_, String>(1)?,
                row.get::<_, String>(2)?,
            ))
        })
        .map_err(store_error)?;
    for row in rows {
        let (origin, id, json) = row.map_err(store_error)?;
        let record: RequestRecord = serde_json::from_str(&json).map_err(store_error)?;
        let request =
            out.entry((origin.clone(), id.clone()))
                .or_insert_with(|| core::RequestDetail {
                    cursor: core::Cursor {
                        at_ms: record.created_ms,
                        machine_id: origin.clone(),
                        request_id: id,
                    },
                    bundle: core::Bundle {
                        at_ms: record.created_ms,
                        resolution: None,
                        dimensions: core::RequestDimensions {
                            machine: origin,
                            caller_machine: Some(record.caller.machine),
                            project: record.caller.project,
                            fleet_project: record.caller.fleet_project,
                            thread: record.caller.thread,
                            task: record.caller.task,
                            component: record.caller.component,
                        },
                        groups: vec![],
                    },
                    model: String::new(),
                    status: String::new(),
                    attempts: vec![],
                });
        request.model = record.model;
        request.status = serde_json::to_value(record.status)
            .map_err(store_error)?
            .as_str()
            .ok_or_else(|| store_error("request status"))?
            .into();
        if request.bundle.groups.is_empty() {
            request.bundle.groups.push(core::AttemptGroup {
                dimensions: core::AttemptDimensions {
                    account: String::new(),
                    account_label: "Not dispatched".into(),
                    provider: String::new(),
                    model: request.model.clone(),
                },
                totals: core::Totals::default(),
            });
        }
    }
    for r in out.values_mut() {
        if let Some(last) = r.bundle.groups.last_mut() {
            last.totals.requests = 1;
        }
    }
    Ok(out.into_values().collect())
}
