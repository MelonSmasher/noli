//! Typed ledger writes. Acknowledgements are sent only after commit succeeds.

use async_trait::async_trait;
use rusqlite::{Connection, params};

use super::store::{GatewayStore, database, json, validate_channel};
use super::{
    AttemptOutcome, AttemptStatus, Ledger, NewAttempt, NewRequest, RecoveryReport, RequestOutcome,
    RequestStatus,
};
use crate::caller::CallerKind;
use crate::canonical::Count;
use crate::ids::{AttemptId, RequestId};
use crate::store::StoreError;

#[async_trait]
impl Ledger for GatewayStore {
    async fn begin_request(&self, request: NewRequest) -> Result<RequestId, StoreError> {
        self.write(move |conn| {
            let tx = conn.transaction().map_err(database)?;
            let mut caller = &request.caller.kind;
            while let CallerKind::Remote { origin, .. } = caller { caller = &origin.kind; }
            let (thread, binding, session, component, task) = match caller {
                CallerKind::ManagedSession { thread_id, binding_id, native_session_id } => (Some(thread_id.as_str()), Some(binding_id.as_str()), Some(native_session_id.as_str()), None, None),
                CallerKind::Background { component, task_id } => (None, None, None, Some(json(component)?), Some(task_id.as_str())),
                CallerKind::Remote { .. } => return Err(StoreError::Corrupt("invalid caller attribution".into())),
            };
            tx.execute("INSERT INTO requests (id, origin_machine, caller_kind, thread_id, binding_id, native_session_id, subagent_hint, component, task_id, project_id, fleet_project_id, client_protocol, requested_model, resolved_model, status, created_ms) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, 'open', ?15)", params![request.id.as_str(), request.origin.as_str(), json(&request.caller.kind)?, thread, binding, session, request.subagent_hint, component, task, request.project_id, request.fleet_project_id, json(&request.client_protocol)?, request.requested_model, request.resolved_model, request.created_ms]).map_err(database)?;
            super::aggregate::refresh_caller_request(&tx, request.id.as_str())?;
            tx.commit().map_err(database)?;
            Ok(request.id)
        }).await
    }

    async fn begin_attempt(&self, attempt: NewAttempt) -> Result<AttemptId, StoreError> {
        validate_channel(&attempt.channel)?;
        self.call(move |writer| {
            let tx = writer.conn.transaction().map_err(database)?;
            let open: bool = tx.query_row("SELECT EXISTS(SELECT 1 FROM requests WHERE id = ?1 AND status = 'open')", [attempt.request.as_str()], |r| r.get(0)).map_err(database)?;
            if !open { return Err(StoreError::NotFound); }
            tx.execute("INSERT INTO attempts (id, request_id, n, account_id, provider, upstream_model, channel, upstream_protocol, route_reason, status, started_ms, injected_tools_json) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, 'open', ?10, ?11)", params![attempt.id.as_str(), attempt.request.as_str(), attempt.n, attempt.account.as_str(), json(&attempt.provider)?, attempt.upstream_model, json(&attempt.channel)?, json(&attempt.upstream_protocol)?, json(&attempt.route_reason)?, attempt.started_ms, json(&attempt.injected_tools)?]).map_err(database)?;
            let model = crate::pricing::card::model_ref(attempt.provider, &attempt.upstream_model);
            let version = crate::pricing::card::at(&tx, &model, attempt.started_ms)?;
            tx.execute("UPDATE attempts SET price_card_id = ?2, cost_kind = ?3 WHERE id = ?1", params![attempt.id.as_str(), version.map(|v|v.id), match crate::pricing::compute::cost_kind(&attempt.channel) { super::CostKind::SubscriptionEquiv => "subscription_equiv", _ => "api_estimate" }]).map_err(database)?;
            super::aggregate::refresh_caller_request(&tx, attempt.request.as_str())?;
            tx.commit().map_err(database)?;
            writer.open_attempts.insert(attempt.id.clone());
            Ok(attempt.id)
        }).await
    }

    fn mark_first_byte(&self, attempt: &AttemptId, at_ms: i64) {
        let attempt = attempt.clone();
        self.buffer(move |writer| {
            if writer.open_attempts.contains(&attempt) {
                writer
                    .first_bytes
                    .entry(attempt)
                    .and_modify(|first| *first = (*first).min(at_ms))
                    .or_insert(at_ms);
            }
        });
    }

    async fn finish_attempt(
        &self,
        attempt: &AttemptId,
        outcome: AttemptOutcome,
    ) -> Result<(), StoreError> {
        if outcome.status == AttemptStatus::Open {
            return Err(StoreError::Corrupt(
                "attempt outcome must be terminal".into(),
            ));
        }
        let attempt = attempt.clone();
        self.call(move |writer| {
            let first = writer.first_bytes.get(&attempt).copied();
            let tx = writer.conn.transaction().map_err(database)?;
            finish_attempt(&tx, &attempt, first, outcome)?;
            crate::replica::usage::enqueue(&tx, attempt.as_str())?;
            let request: String = tx
                .query_row(
                    "SELECT request_id FROM attempts WHERE id=?1",
                    [attempt.as_str()],
                    |row| row.get(0),
                )
                .map_err(database)?;
            super::aggregate::refresh_caller_request(&tx, &request)?;
            tx.commit().map_err(database)?;
            writer.first_bytes.remove(&attempt);
            writer.open_attempts.remove(&attempt);
            Ok(())
        })
        .await?;
        self.usage_changed().notify_one();
        Ok(())
    }

    async fn finish_request(
        &self,
        request: &RequestId,
        outcome: RequestOutcome,
    ) -> Result<(), StoreError> {
        if outcome.status == RequestStatus::Open {
            return Err(StoreError::Corrupt(
                "request outcome must be terminal".into(),
            ));
        }
        let request = request.clone();
        self.write(move |conn| {
            let tx = conn.transaction().map_err(database)?;
            let open: bool = tx.query_row("SELECT EXISTS(SELECT 1 FROM attempts WHERE request_id = ?1 AND status = 'open')", [request.as_str()], |r| r.get(0)).map_err(database)?;
            if open { return Err(StoreError::Corrupt("finish attempts before their request".into())); }
            let changed = tx.execute("UPDATE requests SET status = ?2, resolved_model = COALESCE(?3, resolved_model), first_byte_ms = ?4, finished_ms = ?5 WHERE id = ?1 AND status = 'open'", params![request.as_str(), request_status(outcome.status), outcome.resolved_model, outcome.first_byte_ms, outcome.finished_ms]).map_err(database)?;
            if changed == 0 { return Err(StoreError::NotFound); }
            crate::replica::usage::enqueue_request(&tx, request.as_str())?;
            super::aggregate::refresh_caller_request(&tx, request.as_str())?;
            tx.commit().map_err(database)?;
            Ok(())
        }).await?;
        self.usage_changed().notify_one();
        Ok(())
    }

    fn recover(&self, now_ms: i64) -> Result<RecoveryReport, StoreError> {
        self.call_blocking(move |writer| {
            let report = super::recovery::recover(&mut writer.conn, now_ms)?;
            writer.open_attempts.clear();
            writer.first_bytes.clear();
            Ok(report)
        })
    }
}

fn request_status(status: RequestStatus) -> &'static str {
    match status {
        RequestStatus::Open => "open",
        RequestStatus::Succeeded => "succeeded",
        RequestStatus::Failed => "failed",
        RequestStatus::Cancelled => "cancelled",
        RequestStatus::Interrupted => "interrupted",
    }
}

fn attempt_status(status: AttemptStatus) -> &'static str {
    match status {
        AttemptStatus::Open => "open",
        AttemptStatus::Succeeded => "succeeded",
        AttemptStatus::FailedBeforeDelivery => "failed_before_delivery",
        AttemptStatus::FailedAfterDelivery => "failed_after_delivery",
        AttemptStatus::Cancelled => "cancelled",
        AttemptStatus::Interrupted => "interrupted",
    }
}

fn count(count: Count) -> Result<(Option<i64>, &'static str), StoreError> {
    Ok(match count {
        Count::Reported(n) => (Some(super::store::sqlite_integer(n)?), "reported"),
        Count::Estimated(n) => (Some(super::store::sqlite_integer(n)?), "estimated"),
        Count::Unknown => (None, "unknown"),
    })
}

fn finish_attempt(
    conn: &Connection,
    id: &AttemptId,
    first: Option<i64>,
    outcome: AttemptOutcome,
) -> Result<(), StoreError> {
    let (card_id, channel): (Option<String>, String) = conn
        .query_row(
            "SELECT price_card_id, channel FROM attempts WHERE id = ?1 AND status = 'open'",
            [id.as_str()],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .map_err(database)?;
    let version = card_id
        .map(|id| {
            let json: String = conn
                .query_row(
                    "SELECT card_json FROM price_cards WHERE id = ?1",
                    [&id],
                    |r| r.get(0),
                )
                .map_err(database)?;
            Ok::<_, StoreError>(crate::pricing::PriceVersion {
                id,
                card: serde_json::from_str(&json).map_err(database)?,
                effective_from_ms: 0,
            })
        })
        .transpose()?;
    let channel = serde_json::from_str(&channel).map_err(database)?;
    let cost = crate::pricing::compute::compute(version.as_ref(), &outcome.accounting, &channel);
    let input = count(outcome.usage.input)?;
    let output = count(outcome.usage.output)?;
    let cache_read = count(outcome.usage.cache_read)?;
    let cache_write = count(outcome.usage.cache_write)?;
    let cache_write_5m = count(outcome.usage.cache_write_5m)?;
    let cache_write_1h = count(outcome.usage.cache_write_1h)?;
    let reasoning = count(outcome.usage.reasoning)?;
    let images = count(outcome.usage.images)?;
    let web_search = count(outcome.usage.web_search_calls)?;
    let kind = match cost.kind {
        super::CostKind::ApiEstimate => "api_estimate",
        super::CostKind::SubscriptionEquiv => "subscription_equiv",
        super::CostKind::Unknown => "unknown",
    };
    let error = outcome.error_class.as_ref().map(json).transpose()?;
    let failure = outcome.failure.as_ref().and_then(super::AttemptFailure::from_error).as_ref().map(json).transpose()?;
    let changed = conn.execute("UPDATE attempts SET status = ?2, http_status = ?3, error_class = ?4, retry_after_ms = ?5, upstream_response_id = ?6, first_byte_ms = ?7, finished_ms = ?8, input = ?9, input_quality = ?10, output = ?11, output_quality = ?12, cache_read = ?13, cache_read_quality = ?14, cache_write_5m = ?15, cache_write_5m_quality = ?16, cache_write_1h = ?17, cache_write_1h_quality = ?18, reasoning = ?19, reasoning_quality = ?20, images = ?21, images_quality = ?22, web_search_calls = ?23, web_search_calls_quality = ?24, price_card_id = ?25, cost_micros = ?26, cost_kind = ?27, cache_write = ?28, cache_write_quality = ?29, accounting_json = ?30, failure_json = ?31, cost_partial = ?32 WHERE id = ?1 AND status = 'open'", params![id.as_str(), attempt_status(outcome.status), outcome.http_status, error, outcome.retry_after_ms.map(super::store::sqlite_integer).transpose()?, outcome.upstream_response_id, first, outcome.finished_ms, input.0, input.1, output.0, output.1, cache_read.0, cache_read.1, cache_write_5m.0, cache_write_5m.1, cache_write_1h.0, cache_write_1h.1, reasoning.0, reasoning.1, images.0, images.1, web_search.0, web_search.1, cost.price_card_id, cost.cost_micros.map(super::store::sqlite_integer).transpose()?, kind, cache_write.0, cache_write.1, json(&outcome.accounting)?, failure, cost.cost_partial]).map_err(database)?;
    if changed == 0 {
        return Err(StoreError::NotFound);
    }
    Ok(())
}
