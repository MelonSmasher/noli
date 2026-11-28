//! Diagnostics owned by this client device, never uploaded to a server.
use std::sync::Arc;
use noli_diagnostics::DiagnosticsLog;
use noli_ui_api::{DiagnosticsFilter, DiagnosticsReport};
use tauri::Manager;

pub struct ClientDiagnostics(pub Arc<DiagnosticsLog>);

impl std::fmt::Debug for ClientDiagnostics {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ClientDiagnostics").finish_non_exhaustive()
    }
}

/// Reads after every queued write is on disk, so an export never shows events
/// whose writes failed. On the blocking pool: this waits for the writer.
async fn report(state: tauri::State<'_, ClientDiagnostics>, filter: DiagnosticsFilter) -> super::Result<DiagnosticsReport> {
    let log = state.0.clone();
    tauri::async_runtime::spawn_blocking(move || log.report_durable(&filter, Vec::new(), false))
        .await.map_err(|_| super::error(noli_ui_api::ErrorClass::Internal, "diagnostics.task", "Client diagnostics could not be read."))?
        .map_err(|error| super::error(error.class, error.code, error.to_string()))
}

#[tauri::command]
pub async fn client_diagnostics_get(window: tauri::WebviewWindow, state: tauri::State<'_, ClientDiagnostics>, filter: DiagnosticsFilter) -> super::Result<DiagnosticsReport> {
    super::require_main_webview(window.label())?;
    report(state, filter).await
}

#[tauri::command]
pub async fn client_diagnostics_export(window: tauri::WebviewWindow, state: tauri::State<'_, ClientDiagnostics>, filter: DiagnosticsFilter) -> super::Result<DiagnosticsReport> {
    super::require_main_webview(window.label())?;
    report(state, filter).await
}

#[tauri::command]
pub async fn client_diagnostics_capture(window: tauri::WebviewWindow, state: tauri::State<'_, ClientDiagnostics>, duration_minutes: u32) -> super::Result<DiagnosticsReport> {
    super::require_main_webview(window.label())?;
    let log = state.0.clone();
    tauri::async_runtime::spawn_blocking(move || {
        log.capture(duration_minutes)?;
        log.report(&DiagnosticsFilter::default())
    }).await.map_err(|_| super::error(noli_ui_api::ErrorClass::Internal, "diagnostics.task", "Client capture could not be changed."))?
        .map_err(|error| super::error(error.class, error.code, error.to_string()))
}

pub fn log(app: &tauri::AppHandle) -> Arc<DiagnosticsLog> {
    app.state::<ClientDiagnostics>().0.clone()
}

/// One warning per failure, then at most hourly (PERFORMANCE.md section 10).
static RECORD_FAILURES: std::sync::LazyLock<noli_diagnostics::RepeatedFailure> = std::sync::LazyLock::new(Default::default);

/// `record` only queues the file write; storage failures arrive here once the
/// writer has reported them, and stay sticky.
pub async fn record(log: Arc<DiagnosticsLog>, event: noli_ui_api::DiagnosticsEvent) {
    let result = tauri::async_runtime::spawn_blocking(move || log.record(event)).await;
    if matches!(result, Ok(Ok(()))) {
        RECORD_FAILURES.recovered();
    } else if let Some(suppressed) = RECORD_FAILURES.failed("persist") {
        tracing::warn!(suppressed, "Client diagnostic metadata could not be persisted");
    }
}

#[tauri::command]
pub async fn client_diagnostics_record_ui(window: tauri::WebviewWindow, state: tauri::State<'_, ClientDiagnostics>, operation: noli_ui_api::DiagnosticsOperation) -> super::Result<()> {
    super::require_main_webview(window.label())?;
    use noli_ui_api::{DiagnosticsLayer as L, DiagnosticsOperation as O, DiagnosticsOutcome as R, DiagnosticsSubsystem as S};
    if !matches!(operation, O::UiError | O::UiUnhandledRejection | O::UiIpcFailure) {
        return Err(super::error(noli_ui_api::ErrorClass::Input, "diagnostics.operation", "Only UI failure categories are accepted."));
    }
    let log = state.0.clone();
    let event = log.event(S::Client, L::Ui, operation, R::Failed);
    tauri::async_runtime::spawn_blocking(move || log.record(event)).await
        .map_err(|_| super::error(noli_ui_api::ErrorClass::Internal, "diagnostics.task", "UI diagnostic metadata could not be recorded."))?
        .map_err(|error| super::error(error.class, error.code, error.to_string()))
}

#[derive(Default)]
pub struct ConnectionObserver(parking_lot::Mutex<std::collections::HashMap<String, (u8, u32)>>);

impl ConnectionObserver {
    pub fn observe(&self, log: &Arc<DiagnosticsLog>, machines: &[noli_client::MachineView]) {
        use noli_client::{ConnectStage, ConnectionState};
        use noli_ui_api::DiagnosticsConnectionStage as C;
        use noli_ui_api::{DiagnosticsLayer as L, DiagnosticsOperation as O, DiagnosticsOutcome as R, DiagnosticsSubsystem as S};
        let mut seen = self.0.lock();
        for machine in machines {
            let (key, stage, outcome, attempt, retry) = match &machine.state {
                ConnectionState::Connecting { attempt, stage } => {
                    let (key, stage) = match stage {
                        ConnectStage::StartingServer => (0, C::StartingServer),
                        // Still server startup for diagnostics; their own keys record the transitions.
                        ConnectStage::UpgradingDatabase => (6, C::StartingServer),
                        ConnectStage::WaitingForPreviousServer => (7, C::StartingServer),
                        ConnectStage::Mesh => (1, C::Mesh),
                        ConnectStage::Handshake => (2, C::Handshake),
                    };
                    ((key, *attempt), stage, R::Started, Some(*attempt), *attempt > 1)
                },
                ConnectionState::Connected { .. } => ((3, 0), C::Connected, R::Succeeded, None, false),
                ConnectionState::Reconnecting { attempt, .. } => ((4, *attempt), C::Backoff, R::Interrupted, Some(*attempt), true),
                ConnectionState::Failed { .. } => ((5, 0), C::Failed, R::Failed, None, false),
            };
            if seen.get(&machine.machine.id) == Some(&key) { continue; }
            seen.insert(machine.machine.id.clone(), key);
            let mut event = log.event(S::Client, L::Client, O::ConnectionState, outcome);
            event.machine_id = Some(log.token(&machine.machine.id));
            event.connection_stage = Some(stage);
            event.attempt_number = attempt;
            event.retry = retry;
            let log = log.clone();
            tauri::async_runtime::spawn(async move { record(log, event).await; });
        }
        seen.retain(|id, _| machines.iter().any(|machine| &machine.machine.id == id));
    }
}

pub fn start_maintenance(log: &Arc<DiagnosticsLog>) {
    let weak = Arc::downgrade(log);
    tauri::async_runtime::spawn(async move {
        let mut interval = tokio::time::interval(std::time::Duration::from_secs(60));
        interval.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
        let failures = noli_diagnostics::RepeatedFailure::default();
        loop {
            interval.tick().await;
            let Some(log) = weak.upgrade() else { break; };
            let result = tauri::async_runtime::spawn_blocking(move || log.maintain()).await;
            if matches!(result, Ok(Ok(()))) {
                if failures.recovered() { tracing::info!("Client diagnostic retention maintenance recovered"); }
            } else if let Some(suppressed) = failures.failed("maintain") {
                // Storage failure is sticky: without this, the same line repeats every minute.
                tracing::warn!(suppressed, "Client diagnostic retention maintenance is unavailable");
            }
        }
    });
}
