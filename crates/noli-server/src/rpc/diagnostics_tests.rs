#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
use super::*;
use super::gateway_tests::fixture;
use ui::*;

async fn command(shared: &Arc<Shared>, scopes: Vec<Scope>, command: UiCommand) -> Outcome {
    Box::pin(run(shared,&Caller {session_id:"diagnostic-session".into(),scopes,mesh_peer:None,lifetime:None,forge_controller:None},Some("private-trace-secret".into()),Some(5000),
        CommandRequest {command_id:None,expected:None,command},CancellationToken::new())).await
}
fn report(outcome: Outcome) -> DiagnosticsReport {
    match outcome {
        Outcome::Ok {result: UiCommandResult::DiagnosticsGet(report) | UiCommandResult::DiagnosticsExport(report) | UiCommandResult::DiagnosticsCapture(report)} => report,
        outcome => panic!("expected diagnostics report: {outcome:?}"),
    }
}

#[tokio::test]
async fn diagnostics_all_paths_require_admin_and_capture_is_ephemeral() {
    let (_dir,shared)=fixture();
    let filter=DiagnosticsFilter::default();
    for operation in [UiCommand::DiagnosticsGet {filter:filter.clone()},UiCommand::DiagnosticsExport {filter:filter.clone()},UiCommand::DiagnosticsCapture {duration_minutes:5}] {
        assert_eq!(operation.meta().scope,Scope::Admin);
        assert_eq!(operation.meta().target,Target::Server);
        for scopes in [vec![],vec![Scope::Read],vec![Scope::Operate],vec![Scope::Read,Scope::Operate]] {
            let Outcome::Err {error}=command(&shared,scopes,operation.clone()).await else {panic!("nonadmin admitted");};
            assert_eq!(error.class,ErrorClass::Auth);
            assert!(!shared.runtime.diagnostics.verbose());
        }
    }
    assert_eq!(UiCommand::DiagnosticsCapture {duration_minutes:5}.meta().effect,Effect::Ephemeral);
    let head=shared.core.head().unwrap();
    let captured=report(command(&shared,vec![Scope::Admin],UiCommand::DiagnosticsCapture {duration_minutes:5}).await);
    assert!(captured.capture_until_ms.unwrap()>noli_diagnostics::now_ms());
    assert!(shared.runtime.diagnostics.verbose());
    let stopped=report(command(&shared,vec![Scope::Admin],UiCommand::DiagnosticsCapture {duration_minutes:0}).await);
    assert_eq!(stopped.capture_until_ms,None);
    assert_eq!(head,shared.core.head().unwrap());
    let Outcome::Err {error}=command(&shared,vec![Scope::Admin],UiCommand::DiagnosticsCapture {duration_minutes:31}).await else {panic!("unbounded capture");};
    assert_eq!(error.class,ErrorClass::Input);
}

#[tokio::test]
async fn diagnostics_rpc_failures_are_metadata_only_and_exports_match_viewer_filter() {
    let (_dir,shared)=fixture();
    let failed=command(&shared,vec![Scope::Read],UiCommand::WorkspaceDiff {thread_id:"private-thread-secret".into(),path:"private-path".into()}).await;
    assert!(matches!(failed,Outcome::Err {..}));
    let filter=DiagnosticsFilter {thread_id:Some("private-thread-secret".into()),subsystem:Some(DiagnosticsSubsystem::Forge),limit:Some(1000),..Default::default()};
    let viewed=report(command(&shared,vec![Scope::Admin],UiCommand::DiagnosticsGet {filter:filter.clone()}).await);
    assert!(viewed.events.iter().any(|event| event.layer==DiagnosticsLayer::Runtime));
    let event=viewed.events.iter().find(|event|event.layer==DiagnosticsLayer::Dispatch).unwrap();
    assert_eq!(event.command_name,Some(DiagnosticsCommandName::WorkspaceDiff));
    assert_eq!(event.outcome,DiagnosticsOutcome::Failed);
    assert!(event.error_class.is_some());
    assert_eq!(event.thread_id,Some(shared.runtime.diagnostics.token("private-thread-secret")));
    let exported=report(command(&shared,vec![Scope::Admin],UiCommand::DiagnosticsExport {filter}).await);
    assert_eq!(viewed,exported);
    assert!(!serde_json::to_string(&exported).unwrap().contains("private"));
}

#[tokio::test]
async fn diagnostics_gateway_saved_timeline_retains_only_typed_evidence_and_real_fallback() {
    let (_dir,shared)=fixture();
    let now=noli_diagnostics::now_ms()-1000;
    let failure=noli_gateway::ledger::AttemptFailure::Upstream {diagnostic:noli_gateway::canonical::UpstreamDiagnostic {
        phase:noli_gateway::canonical::UpstreamPhase::WebsocketStream,event:Some(noli_gateway::canonical::UpstreamEvent::Error),
        code:Some(noli_gateway::canonical::UpstreamErrorCode::InvalidValue),error_type:None,
        status_source:noli_gateway::canonical::UpstreamStatusSource::InBand,reported_status:Some(400),
        transport_category:Some(noli_gateway::canonical::UpstreamTransportCategory::CloseFrame),websocket_close_code:Some(1006),context_tokens:None,detail:None,request_id:None,thinking_binding:None,
    }};
    shared.runtime.gateway.store().unwrap().write_blocking(move |db| {
        db.execute("INSERT INTO requests(id,origin_machine,caller_kind,thread_id,binding_id,client_protocol,requested_model,status,created_ms,finished_ms,first_byte_ms) VALUES ('private-request','private-machine','{}','private-thread','private-binding','private-protocol','private-model','succeeded',?1,?2,?3)",rusqlite::params![now,now+500,now+400]).unwrap();
        db.execute("INSERT INTO attempts(id,request_id,n,account_id,provider,upstream_model,channel,upstream_protocol,route_reason,status,started_ms,finished_ms,http_status,failure_json,error_class,upstream_response_id) VALUES ('private-attempt-1','private-request',1,'private-account-1','private-provider','private-model','private-channel','private-protocol','private-route','failed_before_delivery',?1,?2,200,?3,'Bearer private-error','private-response')",rusqlite::params![now,now+250,serde_json::to_string(&failure).unwrap()]).unwrap();
        db.execute("INSERT INTO attempts(id,request_id,n,account_id,provider,upstream_model,channel,upstream_protocol,route_reason,status,started_ms,finished_ms,http_status,first_byte_ms) VALUES ('private-attempt-2','private-request',2,'private-account-2','private-provider','private-model','private-channel','private-protocol','private-route','succeeded',?1,?2,200,?3)",rusqlite::params![now+250,now+500,now+400]).unwrap();
        Ok(())
    }).unwrap();
    let filter=DiagnosticsFilter {subsystem:Some(DiagnosticsSubsystem::Gateway),thread_id:Some("private-thread".into()),since_ms:Some(now),until_ms:Some(now+500),limit:Some(1000)};
    let viewed=report(command(&shared,vec![Scope::Admin],UiCommand::DiagnosticsGet {filter:filter.clone()}).await);
    assert_eq!(viewed.events.len(),3);
    let first=viewed.events.iter().find(|e| e.attempt_number==Some(1)).unwrap();
    let status=first.status.as_ref().unwrap();
    assert_eq!(status.http_status,Some(200)); // Never replace real handshake status with an in-band 400.
    assert_eq!(status.reported_status,Some(400));
    assert_eq!(status.source,DiagnosticsStatusSource::Reported);
    assert_eq!(status.upstream_code,Some(DiagnosticsUpstreamCode::InvalidValue));
    assert_eq!(status.websocket_close_code,Some(1006));
    assert_eq!(first.delivered_output,Some(false));
    assert!(!first.retry && !first.fallback);
    let second=viewed.events.iter().find(|e| e.attempt_number==Some(2)).unwrap();
    assert!(second.retry && second.fallback);
    assert_eq!(second.delivered_output,Some(true));
    assert_eq!(first.duration_ms,Some(250));
    assert_eq!(first.binding_id,Some(shared.runtime.diagnostics.token("private-binding")));
    assert_eq!(first.upstream_response_id,Some(shared.runtime.diagnostics.token("private-response")));
    assert!(!serde_json::to_string(&viewed).unwrap().contains("private"));
    let exported=report(command(&shared,vec![Scope::Admin],UiCommand::DiagnosticsExport {filter}).await);
    assert_eq!(viewed,exported);
    let excluded=report(command(&shared,vec![Scope::Admin],UiCommand::DiagnosticsGet {filter:DiagnosticsFilter {since_ms:Some(now+501),subsystem:Some(DiagnosticsSubsystem::Gateway),..Default::default()}}).await);
    assert!(excluded.events.is_empty());
}

#[tokio::test]
async fn diagnostics_gateway_inferred_transport_and_forged_legacy_metadata_stay_safe() {
    let (_dir,shared)=fixture();
    let now=noli_diagnostics::now_ms()-1000;
    let mut diagnostic=noli_gateway::canonical::UpstreamDiagnostic::inferred(noli_gateway::canonical::UpstreamPhase::Transport);
    diagnostic.transport_category=Some(noli_gateway::canonical::UpstreamTransportCategory::IoReset);
    let failure=serde_json::to_string(&noli_gateway::ledger::AttemptFailure::Upstream {diagnostic}).unwrap();
    shared.runtime.gateway.store().unwrap().write_blocking(move |db| {
        for (id,created,finished) in [("private-request",i64::MIN,now),("private-future",i64::MAX,i64::MAX),("private-negative",-10,-1)] {
            db.execute("INSERT INTO requests(id,origin_machine,caller_kind,thread_id,client_protocol,requested_model,status,created_ms,finished_ms) VALUES (?1,'private-machine','{}','private-thread','private-protocol','private-model','failed',?2,?3)",rusqlite::params![id,created,finished]).unwrap();
        }
        db.execute("INSERT INTO attempts(id,request_id,n,account_id,provider,upstream_model,channel,upstream_protocol,route_reason,status,started_ms,finished_ms,failure_json,error_class) VALUES ('private-attempt','private-request',1,'private-account','private-provider','private-model','private-channel','private-protocol','private-route','failed_before_delivery',?1,?2,?3,'Bearer private-error')",rusqlite::params![i64::MIN,now,failure]).unwrap();
        Ok(())
    }).unwrap();
    let filter=DiagnosticsFilter {subsystem:Some(DiagnosticsSubsystem::Gateway),limit:Some(1000),..Default::default()};
    let viewed=report(command(&shared,vec![Scope::Admin],UiCommand::DiagnosticsGet {filter:filter.clone()}).await);
    assert_eq!(viewed.events.len(),2);
    for event in &viewed.events {
        assert!(event.timestamp_ms>=0 && event.timestamp_ms<=noli_diagnostics::now_ms());
        assert_eq!(event.duration_ms,Some(noli_diagnostics::MAX_AGE_MS as u64));
    }
    let attempt=viewed.events.iter().find(|event|event.attempt_number==Some(1)).unwrap();
    let status=attempt.status.as_ref().unwrap();
    assert_eq!(status.http_status,None);
    assert_eq!(status.reported_status,None);
    assert_eq!(status.source,DiagnosticsStatusSource::Inferred);
    assert_eq!(status.transport_category,Some(DiagnosticsTransportCategory::IoReset));
    assert!(!serde_json::to_string(&viewed).unwrap().contains("private"));
    shared.runtime.gateway.store().unwrap().write_blocking(|db| {
        db.execute("UPDATE attempts SET failure_json='Bearer private-provider-body-secret' WHERE id='private-attempt'",[]).unwrap();
        Ok(())
    }).unwrap();
    let legacy=report(command(&shared,vec![Scope::Admin],UiCommand::DiagnosticsGet {filter}).await);
    assert!(!serde_json::to_string(&legacy).unwrap().contains("private"));
    assert!(legacy.events.iter().all(|event|event.failure_kind.is_none()));
}

#[tokio::test]
async fn diagnostics_exported_thread_filter_precedes_unrelated_gateway_result_cap() {
    let (_dir,shared)=fixture();
    let at=noli_diagnostics::now_ms()-10_000;
    shared.runtime.gateway.store().unwrap().write_blocking(move |db| {
        let tx=db.transaction().unwrap();
        tx.execute("INSERT INTO requests(id,origin_machine,caller_kind,thread_id,client_protocol,requested_model,status,created_ms,finished_ms) VALUES ('target-request','local-machine','{}','target-thread','protocol','model','succeeded',?1,?2)",rusqlite::params![at,at+1]).unwrap();
        for n in 0..1100 {
            tx.execute("INSERT INTO requests(id,origin_machine,caller_kind,thread_id,client_protocol,requested_model,status,created_ms,finished_ms) VALUES (?1,'local-machine','{}',?2,'protocol','model','succeeded',?3,?4)",rusqlite::params![format!("unrelated-{n}"),format!("other-thread-{n}"),at+2+n,at+3+n]).unwrap();
        }
        tx.commit().unwrap();
        Ok(())
    }).unwrap();
    let raw=DiagnosticsFilter {thread_id:Some("target-thread".into()),subsystem:Some(DiagnosticsSubsystem::Gateway),limit:Some(1000),..Default::default()};
    let expected=report(command(&shared,vec![Scope::Admin],UiCommand::DiagnosticsGet {filter:raw.clone()}).await);
    assert_eq!(expected.events.len(),1);
    assert!(!expected.truncated);
    let mut token=raw;
    token.thread_id=expected.events[0].thread_id.clone();
    let actual=report(command(&shared,vec![Scope::Admin],UiCommand::DiagnosticsGet {filter:token.clone()}).await);
    assert_eq!(actual,expected);
    assert_eq!(report(command(&shared,vec![Scope::Admin],UiCommand::DiagnosticsExport {filter:token}).await),expected);
}

#[tokio::test]
async fn diagnostics_preflight_keeps_token_status_local_and_new_codes_bounded_publicly() {
    use noli_gateway::{canonical::{error::PreflightKind, UpstreamDiagnostic, UpstreamErrorCode, UpstreamPhase, UpstreamStatusSource}, ledger::AttemptFailure};
    let (_dir, shared) = fixture();
    let now = noli_diagnostics::now_ms() - 1000;
    let preflight = AttemptFailure::Preflight { kind: PreflightKind::TokenRateLimited, status: Some(429), retry_after_ms: Some(7000) };
    let mut failures = vec![(preflight.clone(), None)];
    for (code, status) in [(UpstreamErrorCode::ApiError, 500), (UpstreamErrorCode::RequestTooLarge, 413)] {
        let mut diagnostic = UpstreamDiagnostic::inferred(UpstreamPhase::HttpResponse);
        diagnostic.code = Some(code);
        diagnostic.error_type = Some(code);
        diagnostic.status_source = UpstreamStatusSource::Http;
        diagnostic.reported_status = Some(status);
        failures.push((AttemptFailure::Upstream { diagnostic }, Some(status)));
    }
    let saved = failures.clone();
    shared.runtime.gateway.store().unwrap().write_blocking(move |db| {
        db.execute("INSERT INTO requests(id,origin_machine,caller_kind,client_protocol,requested_model,status,created_ms,finished_ms) VALUES ('preflight-request','private-machine','{}','protocol','model','failed',?1,?2)", rusqlite::params![now, now+500]).unwrap();
        for (index, (failure, status)) in saved.iter().enumerate() {
            db.execute("INSERT INTO attempts(id,request_id,n,account_id,provider,upstream_model,channel,upstream_protocol,route_reason,status,started_ms,finished_ms,http_status,failure_json) VALUES (?1,'preflight-request',?2,'private-account','provider','model','channel','protocol','route','failed_before_delivery',?3,?4,?5,?6)", rusqlite::params![format!("private-attempt-{index}"), index+1, now, now+250, status, serde_json::to_string(failure).unwrap()]).unwrap();
        }
        Ok(())
    }).unwrap();
    let filter = DiagnosticsFilter { subsystem: Some(DiagnosticsSubsystem::Gateway), since_ms: Some(now), until_ms: Some(now+500), limit: Some(1000), ..Default::default() };
    let viewed = report(command(&shared, vec![Scope::Admin], UiCommand::DiagnosticsGet { filter: filter.clone() }).await);
    let first = viewed.events.iter().find(|event| event.attempt_number == Some(1)).unwrap();
    assert_eq!(first.failure_kind, None);
    assert_eq!(first.error_class, Some(ErrorClass::Unavailable));
    let status = first.status.as_ref().unwrap();
    assert_eq!(status.http_status, None);
    assert_eq!(status.reported_status, None);
    assert_eq!(status.source, DiagnosticsStatusSource::Unknown);
    assert_eq!(status.upstream_phase, None);
    assert_eq!(status.upstream_code, None);
    for (number, http) in [(2, 500), (3, 413)] {
        let event = viewed.events.iter().find(|event| event.attempt_number == Some(number)).unwrap();
        assert_eq!(event.failure_kind, Some(DiagnosticsFailureKind::Upstream));
        let status = event.status.as_ref().unwrap();
        assert_eq!(status.http_status, Some(http));
        assert_eq!(status.reported_status, Some(http));
        assert_eq!(status.upstream_code, Some(DiagnosticsUpstreamCode::Unrecognized));
        assert_eq!(status.upstream_error_type, Some(DiagnosticsUpstreamCode::Unrecognized));
    }
    assert_eq!(report(command(&shared, vec![Scope::Admin], UiCommand::DiagnosticsExport { filter }).await), viewed);
    let persisted = shared.runtime.gateway.store().unwrap().read_blocking(|db| {
        let mut query = db.prepare("SELECT failure_json, http_status FROM attempts ORDER BY n").unwrap();
        Ok(query.query_map([], |row| {
            let json: String = row.get(0)?;
            Ok((serde_json::from_str::<AttemptFailure>(&json).unwrap(), row.get::<_, Option<u16>>(1)?))
        }).unwrap().collect::<rusqlite::Result<Vec<_>>>().unwrap())
    }).unwrap();
    assert_eq!(persisted, failures, "public vocabulary loss must never mutate local evidence");
}
