//! Server-observed dispatch/runtime events and safe local Gateway timeline.
use std::path::Path;
use noli_ui_api::*;
use noli_diagnostics::{DiagnosticsLog, now_ms, validate_filter, MAX_AGE_MS, MAX_EXPORT_EVENTS};
use crate::runtime::{Failure, Result, Runtime};

impl From<noli_diagnostics::DiagnosticsError> for Failure {
    fn from(error: noli_diagnostics::DiagnosticsError) -> Self {
        Self::other(error.class, error.code, error.to_string())
    }
}
fn storage_error(_: impl std::fmt::Display) -> Failure {
    Failure::other(ErrorClass::Storage, "diagnostics.storage", "Diagnostic storage is unavailable.")
}

impl Runtime {
    pub(crate) fn diagnostic_failure(&self, thread: Option<&str>, operation: DiagnosticsOperation, error: &Failure) {
        let mut event = self.diagnostics.event(DiagnosticsSubsystem::Runtime, DiagnosticsLayer::Runtime, operation, DiagnosticsOutcome::Failed);
        event.thread_id = thread.map(|id| self.diagnostics.token(id));
        event.error_class = Some(error.class());
        if self.diagnostics.record(event).is_err() { tracing::warn!("Diagnostic write failed"); }
    }
    pub(crate) fn diagnostic_agent_failure(&self, thread: Option<&str>, operation: DiagnosticsOperation, error: &noli_protocol::AgentError) {
        let mut event = self.diagnostics.event(DiagnosticsSubsystem::Native, DiagnosticsLayer::Runtime, operation, DiagnosticsOutcome::Failed);
        event.thread_id = thread.map(|id| self.diagnostics.token(id));
        event.error_class = Some(crate::runtime::agent_error_class(error));
        if self.diagnostics.record(event).is_err() { tracing::warn!("Diagnostic write failed"); }
    }
    pub async fn diagnostics_report(&self, filter: DiagnosticsFilter) -> Result<DiagnosticsReport> {
        validate_filter(&filter)?;
        let mut events = Vec::new();
        let mut truncated = false;
        if filter.subsystem.is_none_or(|s| s == DiagnosticsSubsystem::Gateway)
            && let Ok(store) = self.gateway.store() {
            let path = store.path().to_owned();
            let since = filter.since_ms.unwrap_or(0).max(now_ms().saturating_sub(MAX_AGE_MS));
            let until = filter.until_ms.unwrap_or_else(now_ms).min(now_ms());
            let thread = filter.thread_id.clone();
            let diagnostics = self.diagnostics.clone();
            let rows = tokio::task::spawn_blocking(move || gateway_rows(&path, since, until, thread.as_deref(), &diagnostics))
                .await.map_err(storage_error)??;
            truncated = rows.len() > MAX_EXPORT_EVENTS;
            for row in rows.into_iter().take(MAX_EXPORT_EVENTS) { events.push(row.into_event(&self.diagnostics)); }
        }
        events.retain(|e| e.timestamp_ms >= now_ms().saturating_sub(MAX_AGE_MS));
        // Exports show only durably written events: snapshot and persistence
        // ticket are taken together, and the wait runs on the blocking pool.
        let diagnostics = self.diagnostics.clone();
        Ok(tokio::task::spawn_blocking(move || diagnostics.report_durable(&filter, events, truncated))
            .await.map_err(storage_error)??)
    }
}

struct GatewayRow {
    timestamp: i64, started: i64, finished: Option<i64>, request: Option<String>, thread: Option<String>,
    attempt: Option<String>, binding: Option<String>, response: Option<String>, machine: Option<String>,
    n: Option<u32>, status: String, http: Option<u16>, delivered: Option<bool>,
    fallback: bool, failure: Option<noli_gateway::ledger::AttemptFailure>,
}
fn gateway_rows(path: &Path, since: i64, until: i64, thread: Option<&str>, log: &DiagnosticsLog) -> Result<Vec<GatewayRow>> {
    let db = rusqlite::Connection::open_with_flags(path, rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY).map_err(storage_error)?;
    db.busy_timeout(std::time::Duration::from_secs(2)).map_err(storage_error)?;
    db.execute_batch("PRAGMA temp_store=MEMORY; CREATE TEMP TABLE diagnostics_threads(id TEXT PRIMARY KEY) WITHOUT ROWID;").map_err(storage_error)?;
    if let Some(thread) = thread {
        if log.is_exported_token(thread) {
            // Walk the covering local attribution index, one distinct raw ID
            // at a time. Only matching IDs enter the memory-only temp table.
            // Resolve before the result LIMIT, never after a global fetch cap.
            let mut threads = db.prepare("SELECT DISTINCT origin_machine,thread_id FROM requests WHERE thread_id IS NOT NULL AND length(thread_id)<=4096 ORDER BY origin_machine,thread_id").map_err(storage_error)?;
            let mut rows = threads.query([]).map_err(storage_error)?;
            while let Some(row) = rows.next().map_err(storage_error)? {
                let raw: &str = row.get_ref(1).map_err(storage_error)?.as_str().map_err(storage_error)?;
                if raw == thread || log.token(raw) == thread {
                    db.execute("INSERT OR IGNORE INTO diagnostics_threads(id) VALUES (?1)", [raw]).map_err(storage_error)?;
                }
            }
        } else {
            db.execute("INSERT INTO diagnostics_threads(id) VALUES (?1)", [thread]).map_err(storage_error)?;
        }
    }
    // UNION retains both request and attempt boundaries. Only the local ledger
    // is read: no replica/fleet data, labels, legacy errors, or provider payloads.
    let mut stmt = db.prepare("SELECT * FROM (
        SELECT COALESCE(r.finished_ms,r.created_ms) AS at_ms,r.created_ms,r.finished_ms,
        CASE WHEN length(r.id)<=4096 THEN r.id END,r.thread_id,NULL,NULL,r.status,NULL,
        CASE WHEN r.status='open' AND r.first_byte_ms IS NULL THEN NULL ELSE r.first_byte_ms IS NOT NULL END,
        0,NULL,r.binding_id,NULL,r.origin_machine
        FROM requests r WHERE COALESCE(r.finished_ms,r.created_ms) BETWEEN ?1 AND ?2 AND (?4 IS NULL OR EXISTS(SELECT 1 FROM diagnostics_threads d WHERE d.id=r.thread_id))
        UNION ALL
        SELECT COALESCE(a.finished_ms,a.started_ms),a.started_ms,a.finished_ms,
        CASE WHEN length(r.id)<=4096 THEN r.id END,r.thread_id,a.id,a.n,a.status,a.http_status,
        CASE WHEN a.status='open' AND a.first_byte_ms IS NULL THEN NULL ELSE a.first_byte_ms IS NOT NULL END,
        CASE WHEN a.n>1 THEN EXISTS(SELECT 1 FROM attempts p WHERE p.request_id=a.request_id AND p.n<a.n AND (p.account_id<>a.account_id OR p.upstream_protocol<>a.upstream_protocol)) ELSE 0 END,
        CASE WHEN length(a.failure_json)<=4096 THEN a.failure_json END,r.binding_id,a.upstream_response_id,r.origin_machine
        FROM attempts a JOIN requests r ON r.id=a.request_id
        WHERE COALESCE(a.finished_ms,a.started_ms) BETWEEN ?1 AND ?2 AND (?4 IS NULL OR EXISTS(SELECT 1 FROM diagnostics_threads d WHERE d.id=r.thread_id))
        ) ORDER BY at_ms DESC LIMIT ?3").map_err(storage_error)?;
    stmt.query_map(rusqlite::params![since, until, MAX_EXPORT_EVENTS as i64 + 1, thread], |r| {
        let failure: Option<String> = r.get(11)?;
        fn id(r: &rusqlite::Row<'_>, n: usize) -> rusqlite::Result<Option<String>> {
            use rusqlite::types::ValueRef;
            match r.get_ref(n)? { ValueRef::Text(text) if text.len() <= 4096 => Ok(std::str::from_utf8(text).ok().map(str::to_owned)), _ => Ok(None) }
        }
        Ok(GatewayRow {timestamp:r.get(0)?,started:r.get(1)?,finished:r.get(2)?,request:id(r,3)?,thread:id(r,4)?,attempt:id(r,5)?,n:r.get(6)?,status:r.get(7)?,http:r.get(8)?,delivered:r.get(9)?,fallback:r.get(10)?,failure:failure.and_then(|s| serde_json::from_str(&s).ok()),binding:id(r,12)?,response:id(r,13)?,machine:id(r,14)?})
    }).map_err(storage_error)?.collect::<rusqlite::Result<Vec<_>>>().map_err(storage_error)
}

macro_rules! project_enum {
    ($value:expr, $from:ident, $to:ident; $($variant:ident),+; fallback $fallback:expr) => {
        match $value { $($from::$variant => $to::$variant),+, _ => $fallback }
    };
    ($value:expr, $from:ident, $to:ident; $($variant:ident),+ $(,)?) => {
        match $value { $($from::$variant => $to::$variant),+ }
    };
}

fn upstream_code(value: noli_gateway::canonical::UpstreamErrorCode) -> DiagnosticsUpstreamCode {
    use noli_gateway::canonical::UpstreamErrorCode;
    // Public diagnostics is a version-stable allowlist. New local/v2-replica
    // ApiError/RequestTooLarge tokens stay exact there; this older public DTO
    // deliberately represents codes outside its vocabulary as Unrecognized.
    project_enum!(value, UpstreamErrorCode, DiagnosticsUpstreamCode;
        InvalidValue, InvalidRequestError, InvalidRequest, InvalidArgument, InvalidPreviousResponseId, PreviousResponseNotFound, ResponseNotFound,
        UnsupportedNativeInflightMessage, ServerError, InternalServerError, InternalError, UpstreamError, RateLimitExceeded, RateLimitError,
        InsufficientQuota, UsageLimitReached, UsageNotIncluded, BillingHardLimitReached, InvalidApiKey, TokenExpired, TokenRevoked,
        ExpiredToken, AccountDeactivated, AuthenticationError, PermissionError, ContextLengthExceeded, ContextWindowExceeded,
        ContextTooLarge, ModelNotFound, NotFoundError, OverloadedError, RequestTimeout, Timeout, Unrecognized;
        fallback DiagnosticsUpstreamCode::Unrecognized)
}
impl GatewayRow {
    fn into_event(self, log: &DiagnosticsLog) -> DiagnosticsEvent {
        use noli_gateway::canonical::{TimeoutPhase, UpstreamPhase, UpstreamEvent, UpstreamTransportCategory, UpstreamStatusSource};
        use noli_gateway::ledger::AttemptFailure;
        let attempt = self.n.is_some();
        let outcome = match self.status.as_str() {
            "open" => DiagnosticsOutcome::Started, "succeeded" => DiagnosticsOutcome::Succeeded,
            "failed" | "failed_before_delivery" | "failed_after_delivery" => DiagnosticsOutcome::Failed,
            "cancelled" => DiagnosticsOutcome::Cancelled, "interrupted" => DiagnosticsOutcome::Interrupted, _ => DiagnosticsOutcome::Unknown,
        };
        let mut event = log.event(DiagnosticsSubsystem::Gateway, if attempt {DiagnosticsLayer::Attempt} else {DiagnosticsLayer::Request}, if attempt {DiagnosticsOperation::GatewayAttempt} else {DiagnosticsOperation::GatewayRequest}, outcome);
        event.timestamp_ms = self.timestamp;
        event.thread_id = self.thread.as_deref().map(|id| log.token(id));
        event.request_id = self.request.as_deref().map(|id| log.token(id));
        event.correlation_id = event.request_id.clone();
        event.attempt_id = self.attempt.as_deref().map(|id| log.token(id));
        event.binding_id = self.binding.as_deref().map(|id| log.token(id));
        event.upstream_response_id = self.response.as_deref().map(|id| log.token(id));
        event.machine_id = self.machine.as_deref().map(|id| log.token(id));
        event.duration_ms = self.finished.map(|finished| finished.saturating_sub(self.started).max(0) as u64);
        event.attempt_number = self.n;
        event.retry = self.n.is_some_and(|n| n > 1);
        event.fallback = self.fallback;
        event.delivered_output = self.delivered;
        let mut status = DiagnosticsStatus {http_status: self.http.filter(|s| (100..=599).contains(s)), reported_status: None,
            source: if self.http.is_some() {DiagnosticsStatusSource::Reported} else {DiagnosticsStatusSource::Unknown},
            upstream_phase: None, upstream_event: None, upstream_code: None, upstream_error_type: None, transport_category:None,websocket_close_code:None};
        if let Some(failure) = self.failure {
            event.failure_kind = match failure {
                AttemptFailure::Timeout { .. } => Some(DiagnosticsFailureKind::Timeout),
                AttemptFailure::Cancelled => Some(DiagnosticsFailureKind::Cancelled),
                AttemptFailure::Interrupted => Some(DiagnosticsFailureKind::Interrupted),
                AttemptFailure::Unauthorized => Some(DiagnosticsFailureKind::Unauthorized),
                AttemptFailure::Internal => Some(DiagnosticsFailureKind::Internal),
                AttemptFailure::Upstream { .. } => Some(DiagnosticsFailureKind::Upstream),
                // This bounded public enum has no credential-preparation kind.
                // Do not mislabel it caller-auth, inference, or internal failure.
                AttemptFailure::Preflight { .. } => None,
            };
            match failure {
                AttemptFailure::Timeout { phase } => {
                    event.timeout_phase = Some(project_enum!(phase, TimeoutPhase, DiagnosticsTimeoutPhase; Admission, FirstEvent, StreamIdle, Delivery, Total));
                    event.error_class = Some(ErrorClass::Transport);
                }
                AttemptFailure::Cancelled => event.error_class = Some(ErrorClass::Cancelled),
                AttemptFailure::Interrupted => event.error_class = Some(ErrorClass::Unavailable),
                AttemptFailure::Unauthorized => event.error_class = Some(ErrorClass::Auth),
                AttemptFailure::Internal => event.error_class = Some(ErrorClass::Internal),
                AttemptFailure::Preflight { kind, .. } => {
                    use noli_gateway::canonical::error::PreflightKind;
                    event.error_class = Some(match kind {
                        PreflightKind::MissingCredential | PreflightKind::NeedsSignIn
                        | PreflightKind::TokenRejected | PreflightKind::TokenDeclined
                        | PreflightKind::TokenExpired | PreflightKind::TokenAccountHold
                        | PreflightKind::TokenInvalidScope => ErrorClass::Auth,
                        PreflightKind::TokenTransport | PreflightKind::TokenInvalidResponse => ErrorClass::Transport,
                        _ => ErrorClass::Unavailable,
                    });
                    // Endpoint status/retry/category remain in local ledger and
                    // v2 Usage; none is an inference HTTP/reported status.
                }
                AttemptFailure::Upstream { diagnostic } => {
                    event.error_class = Some(ErrorClass::Transport);
                    status.reported_status = diagnostic.reported_status.filter(|s| (100..=599).contains(s));
                    status.http_status = diagnostic.http_status().or(status.http_status).filter(|s| (100..=599).contains(s));
                    status.source = match diagnostic.status_source { UpstreamStatusSource::Inferred => DiagnosticsStatusSource::Inferred, _ => DiagnosticsStatusSource::Reported };
                    status.upstream_phase = Some(project_enum!(diagnostic.phase, UpstreamPhase, DiagnosticsUpstreamPhase; HttpResponse, WebsocketHandshake, SseStream, WebsocketStream, Transport, Decode));
                    status.upstream_event = diagnostic.event.map(|value| project_enum!(value, UpstreamEvent, DiagnosticsUpstreamEvent; Error, ResponseFailed, ConnectionClosed, InvalidFrame));
                    status.upstream_code = diagnostic.code.map(upstream_code);
                    status.upstream_error_type = diagnostic.error_type.map(upstream_code);
                    status.transport_category = diagnostic.transport_category.map(|value| project_enum!(value, UpstreamTransportCategory, DiagnosticsTransportCategory; Eof, CloseFrame, IoReset, IoAborted, IoBrokenPipe, IoTimedOut, IoOther, Tls, Protocol, Capacity, ReadFailure));
                    status.websocket_close_code = diagnostic.websocket_close_code;
                }
            }
        }
        event.status = Some(status);
        event
    }
}
