//! Private CI browser qualification through the real native Pool and app-owned server.
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
#[path = "../tests/support/mod.rs"] mod support;
#[path = "../../noli-forge/tests/ci_native.rs"] mod provider;
use std::{collections::{BTreeMap, BTreeSet}, path::PathBuf, sync::Arc, time::Duration};
use axum::{Json, Router, extract::{State, WebSocketUpgrade, ws::Message}, response::IntoResponse, routing::{get, post}, middleware::{self, Next}, http::{Request, StatusCode, HeaderValue}, body::Body};
use noli_client::{Pool, PoolConfig, PoolEvent, Registry, BundledServers, ConnectOptions, ClientInfo, ClientCall, MeshClient, StreamBatch, StreamEvent, THIS_DEVICE};
use noli_core::{Core, CommandId, DecidedEvent, ForgeRemoteBinding, ForgeRemoteDirection, ProjectId};
use noli_ui_api::*;
use serde_json::{Value, json};
use tokio::{net::TcpListener, sync::{broadcast, Notify}, time::Instant};
use tokio_util::sync::CancellationToken;
use subtle::ConstantTimeEq;
struct Bridge { pool:Arc<Pool>, events:broadcast::Sender<Value>, manifest:Value, capability:String, stop:CancellationToken, bindings:Vec<(ForgeRepositoryRef,ForgeAccountId,ForgeAccountId)>, providers:Vec<provider::Fixture>, delivery:parking_lot::Mutex<Delivery>, delivery_changed:Notify, pull:tokio::sync::Mutex<()>, ci_permissions:parking_lot::Mutex<Option<Vec<Value>>>, ci_repository_status:parking_lot::Mutex<Option<Vec<(String,u16)>>> }

const DELIVERY_LIMIT: usize = 128;
const FRAME_LIMIT: usize = 2048;
const REQUEST_DEADLINE: Duration = Duration::from_secs(90);

#[derive(Clone, Copy, PartialEq, Eq, serde::Deserialize, serde::Serialize)]
#[serde(rename_all = "snake_case")]
enum DeliveryKind { PrepareReply, ServerBatch, BeforePull }

#[derive(serde::Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct DeliveryArm {
    id:String, group:String, kind:DeliveryKind, machine_id:String,
    subject:ForgeApprovalSubject, stream_id:u64, source_revision:String,
    #[serde(default = "default_hold_ms")]
    timeout_ms:u64,
}
fn default_hold_ms()->u64 { 30_000 }
#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct DeliveryId { id:String }
#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct DeliveryEmpty {}
#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct ControllerPrepare { proposal:ForgeWriteProposal }
#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct CiWritePermission { allowed:bool }
#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct CiRepositoryMissing { missing:bool }
fn empty_args(args:&Value)->std::result::Result<(),UiError> {
    serde_json::from_value::<DeliveryEmpty>(args.clone()).map(|_|()).map_err(|_|error("Expected empty fixture arguments"))
}

#[derive(Clone)]
struct Membership { subject:ForgeApprovalSubject, operation_id:String, principal:ForgeMutationOwner }
#[derive(Clone)]
struct DeliveryFrame {
    seq:u64, envelope_index:usize, item_index:usize, machine_id:String,
    stream_id:u64, server_id:String, source_revision:String,
    publication:ServerInfoPublication, members:Vec<Membership>,
}
impl DeliveryFrame {
    fn operations(&self, subject:&ForgeApprovalSubject)->Vec<String> {
        self.members.iter().filter(|member| &member.subject == subject)
            .map(|member|member.operation_id.clone()).collect()
    }
    fn evidence(&self, phase:&str, subject:Option<&ForgeApprovalSubject>)->Value {
        let operations:Vec<_> = self.members.iter().filter(|member| subject.is_none_or(|subject| &member.subject == subject))
            .map(|member| &member.operation_id).collect();
        json!({"phase":phase,"seq":self.seq,"envelopeIndex":self.envelope_index,"itemIndex":self.item_index,
            "machineId":self.machine_id,"streamId":self.stream_id,"serverId":self.server_id,
            "sourceRevision":self.source_revision,"publication":self.publication,"operationIds":operations})
    }
}
struct DeliveryGroup {
    machine_id:String, subject:ForgeApprovalSubject, stream_id:u64, server_id:String,
    source_revision:String, baseline:Vec<String>, call_started:bool,
    operation_id:Option<String>, principal:Option<ForgeMutationOwner>, frames:Vec<DeliveryFrame>,
    native_outcome:&'static str, native_error:Option<Value>,
}
struct DeliveryGate {
    group:String, kind:DeliveryKind, phase:&'static str, deadline:Instant, release:CancellationToken,
}
#[derive(Default)]
struct Delivery {
    gates:BTreeMap<String,DeliveryGate>, groups:BTreeMap<String,DeliveryGroup>,
    streams:BTreeMap<u64,DeliveryFrame>, server_streams:BTreeSet<u64>, frames:Vec<Value>,
}
impl Delivery {
    fn expire(&mut self) {
        for gate in self.gates.values_mut() {
            if matches!(gate.phase,"armed"|"held") && Instant::now() >= gate.deadline {
                gate.phase="expired"; gate.release.cancel();
            }
        }
    }
    fn status(&self,id:&str)->std::result::Result<Value,UiError> {
        let gate=self.gates.get(id).ok_or_else(||error("Unknown delivery gate"))?;
        let group=&self.groups[&gate.group];
        let correlated=group.operation_id.as_ref().is_some_and(|id|group.frames.iter().any(|frame|
            frame.members.iter().any(|member|member.operation_id == *id && member.subject == group.subject
                && Some(&member.principal) == group.principal.as_ref())));
        Ok(json!({"id":id,"group":gate.group,"kind":gate.kind,"phase":gate.phase,
            "operationId":group.operation_id,"correlated":correlated,"baselineOperationIds":group.baseline,
            "nativeOutcome":group.native_outcome,"error":group.native_error,
            "frames":group.frames.iter().map(|frame|frame.evidence("pulled",Some(&group.subject))).collect::<Vec<_>>()}))
    }
    fn release_all(&mut self,phase:&'static str) {
        for gate in self.gates.values_mut() {
            if matches!(gate.phase,"armed"|"held") { gate.phase=phase; gate.release.cancel(); }
        }
    }
}

fn fixture_subject(bridge:&Bridge,subject:&ForgeApprovalSubject)->bool {
    matches!(subject,ForgeApprovalSubject::RepositoryHuman { repository } if bridge.bindings.iter().any(|(known,_,_)|known == repository))
}

fn arm_delivery(bridge:&Bridge,args:&Value)->std::result::Result<Value,UiError> {
    let arm:DeliveryArm=serde_json::from_value(args.clone()).map_err(|_|error("Invalid delivery arm"))?;
    if arm.id.is_empty() || arm.id.len()>80 || arm.group.is_empty() || arm.group.len()>80
        || !(1000..=60_000).contains(&arm.timeout_ms) || arm.machine_id != THIS_DEVICE
        || !fixture_subject(bridge,&arm.subject) { return Err(error("Invalid delivery selectors")); }
    let mut delivery=bridge.delivery.lock(); delivery.expire();
    if delivery.gates.len()>=DELIVERY_LIMIT || delivery.gates.contains_key(&arm.id) { return Err(error("Duplicate or exhausted delivery gates")); }
    if !delivery.server_streams.contains(&arm.stream_id) { return Err(error("Delivery gate requires an open server stream")); }
    let observed=delivery.streams.get(&arm.stream_id).ok_or_else(||error("Server stream has no returned native frame"))?;
    if observed.machine_id != arm.machine_id || observed.source_revision != arm.source_revision || arm.source_revision.is_empty() {
        return Err(error("Delivery selector is not the current returned native source"));
    }
    if let Some(group)=delivery.groups.get(&arm.group) {
        if group.machine_id != arm.machine_id || group.subject != arm.subject || group.stream_id != arm.stream_id
            || group.source_revision != arm.source_revision || group.call_started { return Err(error("Delivery group selectors differ or Prepare already started")); }
    } else {
        if delivery.gates.values().any(|gate|matches!(gate.phase,"armed"|"held")
            && delivery.groups[&gate.group].subject == arm.subject && delivery.groups[&gate.group].native_outcome == "pending") {
            return Err(error("Only one not-yet-returned Prepare group per subject"));
        }
        let group=DeliveryGroup { machine_id:arm.machine_id, subject:arm.subject.clone(),stream_id:arm.stream_id,
            server_id:observed.server_id.clone(),source_revision:arm.source_revision,baseline:observed.operations(&arm.subject),
            call_started:false,operation_id:None,principal:None,frames:Vec::new(),native_outcome:"pending",native_error:None };
        delivery.groups.insert(arm.group.clone(),group);
    }
    if delivery.gates.values().any(|gate|gate.group == arm.group && gate.kind == arm.kind) { return Err(error("Duplicate delivery kind in group")); }
    delivery.gates.insert(arm.id.clone(),DeliveryGate { group:arm.group,kind:arm.kind,phase:"armed",
        deadline:Instant::now()+Duration::from_millis(arm.timeout_ms),release:CancellationToken::new() });
    let status=delivery.status(&arm.id)?;
    drop(delivery); bridge.delivery_changed.notify_one(); Ok(status)
}

async fn hold_delivery(bridge:&Bridge,id:&str)->std::result::Result<(),UiError> {
    let (release,deadline)={
        let mut delivery=bridge.delivery.lock(); delivery.expire();
        let gate=delivery.gates.get_mut(id).ok_or_else(||error("Unknown delivery gate"))?;
        if gate.phase != "armed" { return Ok(()); }
        gate.phase="held"; (gate.release.clone(),gate.deadline)
    };
    let phase=tokio::select! { biased;
        _=bridge.stop.cancelled()=>"cancelled",
        _=tokio::time::sleep_until(deadline)=>"expired",
        _=release.cancelled()=>"released",
    };
    let mut delivery=bridge.delivery.lock();
    let gate=delivery.gates.get_mut(id).unwrap();
    if gate.phase == "held" { gate.phase=phase; }
    if gate.phase == "released" { Ok(()) } else { Err(error("Delivery hold cancelled or expired")) }
}

fn gate_for(bridge:&Bridge,kind:DeliveryKind,group:Option<&str>)->Option<String> {
    let mut delivery=bridge.delivery.lock(); delivery.expire();
    delivery.gates.iter().find(|(_,gate)|gate.kind == kind && gate.phase == "armed"
        && group.is_none_or(|group|gate.group == group)).map(|(id,_)|id.clone())
}

// The outer error belongs to fixture cancellation/deadline. The inner result
// is the unchanged return from the one real Pool call, including native errors.
async fn pool_result(bridge:&Bridge,call:ClientCall)->std::result::Result<std::result::Result<UiCommandResult,UiError>,UiError> {
    tokio::select! { biased;
        _=bridge.stop.cancelled()=>Err(error("Fixture stopping")),
        result=tokio::time::timeout(REQUEST_DEADLINE,bridge.pool.call(THIS_DEVICE,call))=>result.map_err(|_|error("Native call deadline elapsed")),
    }
}
async fn pool_call(bridge:&Bridge,call:ClientCall)->std::result::Result<UiCommandResult,UiError> {
    pool_result(bridge,call).await?
}

async fn client_call(bridge:&Bridge,call:ClientCall)->std::result::Result<UiCommandResult,UiError> {
    let group=if let UiCommand::ForgeApprovals { subject,request:ForgeApprovalsRequest::Prepare { .. } }=&call.command {
        let mut delivery=bridge.delivery.lock(); delivery.expire();
        let selected=delivery.gates.values().find(|gate|matches!(gate.phase,"armed"|"held")
            && delivery.groups[&gate.group].subject == *subject && !delivery.groups[&gate.group].call_started).map(|gate|gate.group.clone());
        if selected.is_none() && delivery.gates.values().any(|gate|matches!(gate.phase,"armed"|"held")
            && delivery.groups[&gate.group].subject == *subject) { return Err(error("Arm a new group before the successor Prepare")); }
        if let Some(id)=&selected {
            let group=delivery.groups.get_mut(id).unwrap();
            if group.call_started { return Err(error("Delivery group already owns a Prepare call")); }
            group.call_started=true;
        }
        selected
    } else { None };
    // Exactly one real call. Keep its result intact while the reply gate waits.
    let result=pool_result(bridge,call).await?;
    if let Some(group_id)=group {
        {
            let mut delivery=bridge.delivery.lock();
            let group=delivery.groups.get_mut(&group_id).unwrap();
            group.native_outcome=if result.is_ok() { "success" } else { "error" };
            group.native_error=result.as_ref().err().map(|native|json!({"class":native.class,"code":native.code}));
        }
        if let Ok(UiCommandResult::ForgeApprovals(ForgeApprovalsResponse::Approval(view)))=&result {
            let mut delivery=bridge.delivery.lock();
            let group=delivery.groups.get_mut(&group_id).unwrap();
            let identity=&view.operation.identity;
            if identity.subject != group.subject || view.approval.binding.owner.server_id != group.server_id
                || view.approval.binding.owner.subject != group.subject || view.approval.binding.owner.principal != identity.owner
                || group.baseline.contains(&identity.operation_id) { return Err(error("Prepare returned unexpected native membership")); }
            group.operation_id=Some(identity.operation_id.clone()); group.principal=Some(identity.owner.clone());
        }
        if let Some(id)=gate_for(bridge,DeliveryKind::PrepareReply,Some(&group_id)) { hold_delivery(bridge,&id).await?; }
    }
    result
}

fn batch_frames(batch:&StreamBatch)->std::result::Result<Vec<DeliveryFrame>,UiError> {
    let mut frames=Vec::new();
    for (envelope_index,envelope) in batch.envelopes.iter().enumerate() {
        let StreamEvent::Items { items }=&envelope.event else { continue; };
        for (item_index,item) in items.iter().enumerate() {
            let StreamItem::Server(info)=item else { continue; };
            if info.forge_approval_inputs.len()>DELIVERY_LIMIT || frames.len()>=DELIVERY_LIMIT { return Err(error("Native frame evidence bound exceeded")); }
            let members=info.forge_approval_inputs.iter().filter_map(|input| {
                let TimelineBody::Input { prompt:InputPrompt::ForgeApproval { approval },.. }=&input.body else { return None; };
                let identity=&approval.operation.identity;
                (input.subject == identity.subject && approval.approval.binding.owner.subject == input.subject
                    && approval.approval.binding.owner.server_id == info.server_id && approval.approval.binding.owner.principal == identity.owner)
                    .then(||Membership {subject:input.subject.clone(),operation_id:identity.operation_id.clone(),principal:identity.owner.clone()})
            }).collect();
            frames.push(DeliveryFrame {seq:batch.seq,envelope_index,item_index,machine_id:envelope.machine_id.clone(),
                stream_id:envelope.stream_id,server_id:info.server_id.clone(),source_revision:info.source_revision.clone(),publication:info.publication,members});
        }
    }
    Ok(frames)
}

async fn next_batch(bridge:&Bridge,applied:u64)->std::result::Result<Option<StreamBatch>,UiError> {
    let _pull=bridge.pull.try_lock().map_err(|_|error("Only one main pull may be pending"))?;
    let deadline=Instant::now()+REQUEST_DEADLINE;
    let pending=bridge.pool.next_batch("main",applied); tokio::pin!(pending);
    let batch=loop {
        while let Some(id)=gate_for(bridge,DeliveryKind::BeforePull,None) { hold_delivery(bridge,&id).await?; }
        // A newly armed pre-pull gate also pauses an already pending pull. The same
        // future stays pinned, so no returned batch is thrown away or replayed.
        tokio::select! { biased;
            _=bridge.stop.cancelled()=>return Err(error("Fixture stopping")),
            _=tokio::time::sleep_until(deadline)=>return Err(error("Native pull deadline elapsed")),
            _=bridge.delivery_changed.notified()=>continue,
            batch=&mut pending=>break batch,
        }
    };
    let Some(batch)=batch else { return Ok(None); };
    let frames=batch_frames(&batch)?;
    let holds={
        let mut delivery=bridge.delivery.lock(); delivery.expire();
        if delivery.frames.len()+frames.len()*2>FRAME_LIMIT { return Err(error("Delivery receipt bound exceeded")); }
        for frame in &frames { delivery.frames.push(frame.evidence("pulled",None)); }
        let mut groups=Vec::new();
        let active:BTreeSet<_>=delivery.gates.values().filter(|gate|matches!(gate.phase,"armed"|"held")).map(|gate|gate.group.clone()).collect();
        for (id,group) in &mut delivery.groups {
            // Completed groups retain their receipts without accumulating later
            // scenarios. A released reply still records its first real membership.
            if !active.contains(id) && group.native_outcome == "error" { continue; }
            if !active.contains(id) && group.operation_id.as_ref().is_some_and(|operation|
                group.frames.iter().any(|frame|frame.members.iter().any(|member|member.operation_id == *operation
                    && member.subject == group.subject && Some(&member.principal) == group.principal.as_ref()))) { continue; }
            for frame in &frames {
                if frame.machine_id != group.machine_id || frame.stream_id != group.stream_id || frame.server_id != group.server_id { continue; }
                if group.frames.len()>=DELIVERY_LIMIT { return Err(error("Group frame evidence bound exceeded")); }
                let selected=group.call_started && frame.members.iter().any(|member|member.subject == group.subject
                    && !group.baseline.contains(&member.operation_id) && group.operation_id.as_ref().is_none_or(|actual|actual == &member.operation_id));
                if selected { groups.push(id.clone()); }
                group.frames.push(frame.clone());
            }
        }
        delivery.gates.iter().filter(|(_,gate)|gate.phase == "armed" && gate.kind == DeliveryKind::ServerBatch
            && groups.contains(&gate.group)).map(|(id,_)|id.clone()).collect::<Vec<_>>()
    };
    for id in holds { hold_delivery(bridge,&id).await?; }
    // Receipt means returned from this native handler, not renderer application.
    // Full/source replacement is observed, never rewritten into approval continuity.
    let mut delivery=bridge.delivery.lock();
    for frame in frames {
        delivery.frames.push(frame.evidence("returned",None));
        if delivery.server_streams.contains(&frame.stream_id) { delivery.streams.insert(frame.stream_id,frame); }
    }
    Ok(Some(batch))
}
fn error(message:&str) -> UiError { UiError { class:ErrorClass::Input,code:"ci.fixture".into(),message:message.into(),correlation_id:"ci-private".into(),retry:Retry::Never } }
async fn invoke(State(bridge):State<Arc<Bridge>>,Json(input):Json<Value>) -> Json<Value> {
    let result = tokio::select! { biased;
        _=bridge.stop.cancelled()=>Err(error("Fixture stopping")),
        result=tokio::time::timeout(REQUEST_DEADLINE,dispatch(&bridge,&input))=>result.unwrap_or_else(|_|Err(error("Fixture request deadline elapsed"))),
    };
    Json(match result { Ok(value)=>json!({"ok":true,"value":value}),Err(error)=>json!({"ok":false,"error":error}) })
}
async fn dispatch(bridge:&Arc<Bridge>,input:&Value) -> std::result::Result<Value,UiError> {
    let args=&input["args"];
    if args["machineId"].as_str().is_some_and(|id| id!=THIS_DEVICE) { return Err(error("Unknown private machine")); }
    match input["command"].as_str().unwrap_or_default() {
        "client_machines"=>Ok(json!(bridge.pool.machines())),
        "client_attach"=>{
            let mut delivery=bridge.delivery.lock(); delivery.release_all("cancelled"); delivery.streams.clear(); delivery.server_streams.clear();
            bridge.pool.attach("main"); Ok(Value::Null)
        },
        "client_next"=>Ok(json!(next_batch(bridge,args["applied"].as_u64().unwrap_or(0)).await?)),
        "client_call"=>Ok(json!(client_call(bridge,serde_json::from_value(args["call"].clone()).map_err(|_|error("Invalid call"))?).await?)),
        "client_open"=>{
            let request:StreamRequest=serde_json::from_value(args["stream"].clone()).map_err(|_|error("Invalid stream"))?;
            let server=matches!(request,StreamRequest::Server);
            let mut delivery=bridge.delivery.lock();
            if server && delivery.server_streams.len()>=DELIVERY_LIMIT { return Err(error("Server stream bound exceeded")); }
            let id=bridge.pool.open("main",THIS_DEVICE,request)?;
            if server { delivery.server_streams.insert(id); } Ok(json!(id))
        },
        "client_close"=>{
            let id=args["streamId"].as_u64().ok_or_else(||error("Missing stream"))?;
            let mut delivery=bridge.delivery.lock(); delivery.server_streams.remove(&id); delivery.streams.remove(&id);
            bridge.pool.close("main",THIS_DEVICE,id); Ok(Value::Null)
        },
        "machine_reconnect"=>{bridge.pool.reconnect(THIS_DEVICE)?;Ok(Value::Null)},
        "mesh_status"=>Ok(json!(noli_client::MeshStatus::disabled())),
        "editors_list"=>Ok(json!([])),
        "fixture.manifest"=>Ok(bridge.manifest.clone()),
        "fixture.delivery_arm"=>arm_delivery(bridge,args),
        "fixture.delivery_status" | "fixture.delivery_release" => {
            let request:DeliveryId=serde_json::from_value(args.clone()).map_err(|_|error("Invalid delivery id"))?;
            let mut delivery=bridge.delivery.lock(); delivery.expire();
            if input["command"] == "fixture.delivery_release" {
                let gate=delivery.gates.get_mut(&request.id).ok_or_else(||error("Unknown delivery gate"))?;
                if matches!(gate.phase,"armed"|"held") { gate.phase="released"; gate.release.cancel(); }
            }
            delivery.status(&request.id)
        },
        "fixture.delivery_release_all"=>{
            empty_args(args)?;
            let mut delivery=bridge.delivery.lock(); delivery.expire(); delivery.release_all("released");
            Ok(json!({"gates":delivery.gates.keys().map(|id|delivery.status(id)).collect::<std::result::Result<Vec<_>,_>>()?}))
        },
        "fixture.delivery_receipts"=>{
            empty_args(args)?;
            let mut delivery=bridge.delivery.lock(); delivery.expire();
            let pending=bridge.pool.delivery("main").map(|stats|json!({"pendingEnvelopes":stats.pending_envelopes,
                "pendingBytes":stats.pending_bytes,"unackedBytes":stats.unacked_bytes,"folded":stats.folded}));
            Ok(json!({"gates":delivery.gates.keys().map(|id|delivery.status(id)).collect::<std::result::Result<Vec<_>,_>>()?,
                "frames":delivery.frames,"pending":pending}))
        },
        "fixture.controller_prepare"=>{
            let request:ControllerPrepare=serde_json::from_value(args.clone()).map_err(|_|error("Invalid controller Prepare"))?;
            let subject=ForgeApprovalSubject::RepositoryHuman { repository:request.proposal.target.repository_ref() };
            if !fixture_subject(bridge,&subject) { return Err(error("Controller target is outside the private fixture")); }
            // An independent authenticated HTTP invocation, not a different Mesh or
            // native session. No renderer attachment and no local onprepared intent.
            Ok(json!(client_call(bridge,ClientCall { command:UiCommand::ForgeApprovals {subject,
                request:ForgeApprovalsRequest::Prepare {proposal:request.proposal}},expected:None }).await?))
        },
        "fixture.publish_full"=>{
            empty_args(args)?;
            let UiCommandResult::ServerInfo(before)=pool_call(bridge,ClientCall {command:UiCommand::ServerInfo,expected:None}).await?
                else { return Err(error("Missing native source before Full producer")); };
            // Reverify the unused account through native TLS ingress. The original
            // repository binding and selected account stay unchanged.
            let (_,_,account)=&bridge.bindings[0];
            pool_call(bridge,ClientCall {command:UiCommand::Forge {request:ForgeAccountsRequest::ReconnectToken {
                account:account.clone(),token:ForgeTokenInput(provider::TOKEN_B.into())}},expected:None}).await?;
            let UiCommandResult::ServerInfo(after)=pool_call(bridge,ClientCall {command:UiCommand::ServerInfo,expected:None}).await?
                else { return Err(error("Missing native source after Full producer")); };
            if before.source_revision == after.source_revision || after.source_revision.is_empty() {
                return Err(error("Public account reverify did not change the native source"));
            }
            Ok(json!({"beforeSourceRevision":before.source_revision,"sourceRevision":after.source_revision,
                "publication":after.publication,"changed":true}))
        },
        "fixture.stop"=>{
            empty_args(args)?; bridge.stop.cancel(); bridge.delivery.lock().release_all("cancelled");
            bridge.pool.detach("main"); Ok(Value::Null)
        },
        "fixture.bind_other" | "fixture.bind_original" => {
            let (repository,original,other) = &bridge.bindings[0];
            let account = if input["command"] == "fixture.bind_other" { other } else { original };
            let before = bridge.pool.call(THIS_DEVICE,ClientCall { command:UiCommand::Forge { request:ForgeAccountsRequest::Connections },expected:None }).await?;
            bridge.pool.call(THIS_DEVICE,ClientCall { command:UiCommand::Forge { request:ForgeAccountsRequest::BindRepository { repository:repository.clone(),account:account.clone() } },expected:None }).await?;
            let after = bridge.pool.call(THIS_DEVICE,ClientCall { command:UiCommand::Forge { request:ForgeAccountsRequest::Connections },expected:None }).await?;
            Ok(json!({"account_list_unchanged":json!(before)==json!(after)}))
        },
        "fixture.expire_bytes" | "fixture.restore_bytes" => {
            let expired = input["command"] == "fixture.expire_bytes";
            for fixture in &bridge.providers { fixture.data.expired.store(expired,std::sync::atomic::Ordering::SeqCst); }
            Ok(json!({"expired":expired}))
        },
        "fixture.signed_canary" => {
            let attempts:Vec<_> = bridge.providers.iter().flat_map(|fixture| fixture.data.signed.lock().clone()).collect();
            Ok(json!({"requests":attempts.len(),"credential_leaks":attempts.iter().filter(|(auth,cookie)|*auth || *cookie).count()}))
        },
        "fixture.ci_write_permission"=>{
            let request:CiWritePermission=serde_json::from_value(args.clone()).map_err(|_|error("Invalid CI permission control"))?;
            let mut saved=bridge.ci_permissions.lock();
            if request.allowed {
                if let Some(permissions)=saved.as_ref() {
                    for (fixture,permission) in bridge.providers.iter().zip(permissions) {
                        let root=if fixture.origin.provider == ForgeKind::Github { "/api/v3/repos/group/repo" } else { "/api/v4/projects/71" };
                        fixture.replies.lock().get_mut(root).ok_or_else(||error("Missing CI repository fixture"))?.body["permissions"]=permission.clone();
                    }
                    *saved=None;
                }
            } else {
                if saved.is_some() { return Err(error("CI permission change already held")); }
                let permissions=bridge.providers.iter().map(|fixture| {
                    let root=if fixture.origin.provider == ForgeKind::Github { "/api/v3/repos/group/repo" } else { "/api/v4/projects/71" };
                    let replies=fixture.replies.lock();
                    let repository=&replies.get(root).ok_or_else(||error("Missing CI repository fixture"))?.body;
                    let permission=repository.get("permissions").ok_or_else(||error("Enable native actions before denying permission"))?;
                    Ok(permission.clone())
                }).collect::<std::result::Result<Vec<_>,UiError>>()?;
                *saved=Some(permissions);
                // Only provider metadata changes. The production TLS request and
                // permission preflight must produce the rejection themselves.
                for fixture in &bridge.providers {
                    let github=fixture.origin.provider == ForgeKind::Github;
                    let root=if github { "/api/v3/repos/group/repo" } else { "/api/v4/projects/71" };
                    fixture.replies.lock().get_mut(root).ok_or_else(||error("Missing CI repository fixture"))?.body["permissions"]=
                        if github { json!({"push":false}) } else { json!({"project_access":{"access_level":10},"group_access":{"access_level":10}}) };
                }
            }
            Ok(json!({"allowed":request.allowed}))
        },
        "fixture.ci_repository_missing"=>{
            let request:CiRepositoryMissing=serde_json::from_value(args.clone()).map_err(|_|error("Invalid repository availability control"))?;
            let mut saved=bridge.ci_repository_status.lock();
            if request.missing {
                if saved.is_some() { return Err(error("Repository availability change already held")); }
                let statuses=bridge.providers.iter().zip(&bridge.bindings).map(|(fixture,(repository,_,_))| {
                    let prefix=if fixture.origin.provider == ForgeKind::Github { "/api/v3/repositories" } else { "/api/v4/projects" };
                    let path=format!("{prefix}/{}",repository.id.provider_id());
                    let status=fixture.replies.lock().get(&path).ok_or_else(||error("Missing stable repository fixture"))?.status;
                    Ok((path,status))
                }).collect::<std::result::Result<Vec<_>,UiError>>()?;
                for (fixture,(path,_)) in bridge.providers.iter().zip(&statuses) {
                    // Preserve the entire existing provider body. Native transport
                    // classifies its actual TLS 404 response without a fake UiError.
                    fixture.replies.lock().get_mut(path).ok_or_else(||error("Missing stable repository fixture"))?.status=404;
                }
                *saved=Some(statuses);
            } else if let Some(statuses)=saved.as_ref() {
                for (fixture,(path,status)) in bridge.providers.iter().zip(statuses) {
                    fixture.replies.lock().get_mut(path).ok_or_else(||error("Missing stable repository fixture"))?.status=*status;
                }
                *saved=None;
            }
            Ok(json!({"missing":request.missing}))
        },
        "fixture.enable_actions" => {
            let permissions=bridge.ci_permissions.lock();
            if permissions.is_some() { return Err(error("Restore CI permission before enabling actions")); }
            let statuses=bridge.ci_repository_status.lock();
            if statuses.is_some() { return Err(error("Restore repository availability before enabling actions")); }
            for fixture in &bridge.providers { provider::actions::enable(fixture); }
            Ok(Value::Null)
        },
        "fixture.action_counts" => Ok(json!(bridge.providers.iter().map(|fixture|
            json!({"provider":fixture.origin.provider,"effects":fixture.actions.effects.load(std::sync::atomic::Ordering::SeqCst)})).collect::<Vec<_>>())),
        "fixture.large_jobs" => {
            for fixture in &bridge.providers {fixture.large_jobs().map_err(|_|error("Cannot prepare bounded native jobs pages"))?;}
            Ok(json!({"configured_jobs_per_provider":200,"pages_per_provider":4,"jobs_per_page":50}))
        },
        "fixture.requests" => Ok(json!(bridge.providers.iter().map(|fixture|json!({"provider":fixture.origin.provider,"requests":fixture.seen.lock().clone()})).collect::<Vec<_>>())),
        "fixture.reset_requests" => {
            for fixture in &bridge.providers {fixture.seen.lock().clear();}
            Ok(Value::Null)
        },
        "fixture.missing_reports" => {
            for fixture in &bridge.providers {
                if fixture.origin.provider == ForgeKind::Github { fixture.set("/api/v3/repos/group/repo/check-runs/802/annotations",json!([])); }
                else { fixture.replies.lock().get_mut("/api/v4/projects/71/pipelines/501/test_report").ok_or_else(||error("Missing report fixture"))?.status=404; }
            }
            Ok(Value::Null)
        },
        "links_open"=>Err(error("Private CI qualification does not launch external destinations")),
        _=>Err(error("Unsupported desktop command")),
    }
}
async fn events(State(bridge):State<Arc<Bridge>>,upgrade:WebSocketUpgrade)->impl IntoResponse {
    upgrade.protocols([bridge.capability.clone()]).on_upgrade(move|mut socket|async move {
        let mut events=bridge.events.subscribe();
        let mut next=json!({"event":"noli://machines","payload":bridge.pool.machines()});
        loop {
            let sent=tokio::select! { biased;
                _=bridge.stop.cancelled()=>break,
                result=tokio::time::timeout(Duration::from_secs(5),socket.send(Message::Text(next.to_string().into())))=>result,
            };
            if !matches!(sent,Ok(Ok(()))) { break; }
            let event=tokio::select! { _=bridge.stop.cancelled()=>break,event=events.recv()=>event };
            let Ok(event)=event else { break; }; next=event;
        }
    })
}
async fn boundary(State(bridge):State<Arc<Bridge>>,request:Request<Body>,next:Next)->axum::response::Response {
    if request.headers().get("origin").is_some_and(|origin|origin!="http://127.0.0.1:5180"){return StatusCode::FORBIDDEN.into_response();}
    if request.method()!=axum::http::Method::OPTIONS {
        let value=request.headers().get("x-noli-ci-fixture").or_else(||request.headers().get("sec-websocket-protocol")).and_then(|v|v.to_str().ok()).unwrap_or_default();
        if value.len()!=bridge.capability.len() || !bool::from(value.as_bytes().ct_eq(bridge.capability.as_bytes())) {return StatusCode::FORBIDDEN.into_response();}
    }
    let mut response=next.run(request).await;
    response.headers_mut().insert("access-control-allow-origin",HeaderValue::from_static("http://127.0.0.1:5180"));
    response.headers_mut().insert("access-control-allow-methods",HeaderValue::from_static("POST, GET, OPTIONS"));
    response.headers_mut().insert("access-control-allow-headers",HeaderValue::from_static("content-type,x-noli-ci-fixture"));response
}
#[tokio::main]
async fn main()->provider::Result<()> {
    if std::env::var("NOLI_SECRET_STORE").as_deref()!=Ok("file"){return Err("Set NOLI_SECRET_STORE=file; live platform stores are prohibited".into());}
    let server=PathBuf::from(std::env::args().nth(1).ok_or("Pass built server binary")?).canonicalize()?;
    let output=PathBuf::from(std::env::args().nth(2).ok_or("Pass new private output directory")?);
    let enable_actions=std::env::args().nth(3).as_deref()==Some("--enable-actions");
    std::fs::create_dir(&output)?;noli_platform::fs::set_private(&output)?;
    let root=tempfile::Builder::new().prefix("native-profile-").tempdir_in(&output)?.keep();let data=root.join("data");std::fs::create_dir(&data)?;support::managed_selection(&data);
    let providers=[provider::Fixture::start(ForgeKind::Github).await?,provider::Fixture::start(ForgeKind::Gitlab).await?];
    // Install provider permissions before real native credential verification.
    if enable_actions { for fixture in &providers { provider::actions::enable(fixture); } }
    {
        let core=Core::open(&data.join("noli.db"))?;
        for (index,fixture) in providers.iter().enumerate(){
            core.put_forge_ca_policy(fixture.origin.ca_policy.as_ref().unwrap(),fixture.pem.as_bytes())?;core.put_forge_origin(&fixture.origin)?;
            let repository=fixture.context().repository;let project=ProjectId::new(format!("ci-project-{index}"));
            let known=ForgeRepository{repository:repository.clone(),path:"group/repo".into(),web_url:format!("{}/group/repo",fixture.origin.web_base),default_branch:Some("main".into()),upstream:None,fetched_ms:1};
            core.put_forge_repository(&known,None,1)?;
            let remote=format!("{}/group/repo.git",fixture.origin.web_base);
            let mut identity=noli_forge::identity_from_url("origin",&remote,&[fixture.origin.clone()]).ok_or("Private fixture remote must match configured origin")?;
            identity.stable=Some(repository.id.clone());
            let path=root.join(format!("project-{index}"));std::fs::create_dir(&path)?;
            for args in [vec!["init", "--initial-branch=main"], vec!["-c", "user.name=Native CI fixture", "-c", "user.email=ci-fixture@invalid", "-c", "core.hooksPath=/dev/null", "commit", "--allow-empty", "-m", "Private CI fixture"], vec!["remote", "add", "origin", remote.as_str()]] {
                let output=std::process::Command::new("git").args(args).current_dir(&path)
                    .env("GIT_CONFIG_GLOBAL", "/dev/null").env("GIT_CONFIG_SYSTEM", "/dev/null").output()?;
                if !output.status.success() { return Err(format!("Private repository setup failed: {}",String::from_utf8_lossy(&output.stderr)).into()); }
            }
            core.apply(None,&CommandId::generate(),vec![DecidedEvent::ProjectAdded{project_id:project.clone(),name:format!("CI {:?}",fixture.origin.provider),path:path.display().to_string(),is_git:true,default_branch:Some("main".into())},DecidedEvent::ProjectRepositorySet{project_id:project.clone(),repository:Some(identity.clone())}],vec![])?;
            core.bind_forge_remote(&ForgeRemoteBinding{project_id:project,remote:"origin".into(),direction:ForgeRemoteDirection::Fetch,locator_key:identity.key,origin:repository.origin,stable:Some(repository.id)})?;
        }
    }
    let bundle=root.join("bundle");std::fs::create_dir(&bundle)?;
    let(os,arch)=noli_client::bundle::normalize_platform(std::env::consts::OS,std::env::consts::ARCH).map_err(std::io::Error::other)?;
    #[cfg(unix)]
    std::os::unix::fs::symlink(&server,bundle.join(format!("noli-server-{os}-{arch}")))?;
    #[cfg(windows)]
    std::fs::hard_link(&server,bundle.join(format!("noli-server-{os}-{arch}")))?;
    let(events_tx,_)=broadcast::channel(64);let sender=events_tx.clone();
    let pool=Pool::start(Registry::load(root.join("machines.json"))?,PoolConfig{bundles:Arc::new(BundledServers::new(&bundle)),options:ConnectOptions::new(ClientInfo { name: "CI UI qualification".into(), version: "private".into(), device: "ci-ui".into(), kind: None }),local_server_dir:root.join("server"),local_data_dir:data,mesh:MeshClient::new(root.join("no-mesh.sock"))},Arc::new(move|event|{let PoolEvent::Machines(machines)=event;let _=sender.send(json!({"event":"noli://machines","payload":machines}));}));
    tokio::time::timeout(Duration::from_secs(45),async{loop{if pool.machines().iter().any(|m|matches!(m.state,noli_client::ConnectionState::Connected{..})){break;}tokio::time::sleep(Duration::from_millis(50)).await;}}).await?;
    let mut contexts=Vec::new(); let mut bindings=Vec::new();
    for fixture in &providers {
        let result=pool.call(THIS_DEVICE,ClientCall{command:UiCommand::Forge{request:ForgeAccountsRequest::ConnectToken{origin:fixture.origin.id.clone(),token:ForgeTokenInput(provider::TOKEN.into()),scope:ForgeCredentialScope::ThisMachine}},expected:None}).await.map_err(|error|format!("{}: {}",error.code,error.message))?;
        let UiCommandResult::Forge(ForgeAccountsResponse::ConnectToken(account))=result else{return Err("Missing native account receipt".into());};
        let result=pool.call(THIS_DEVICE,ClientCall{command:UiCommand::Forge{request:ForgeAccountsRequest::ConnectToken{origin:fixture.origin.id.clone(),token:ForgeTokenInput(provider::TOKEN_B.into()),scope:ForgeCredentialScope::ThisMachine}},expected:None}).await.map_err(|error|format!("{}: {}",error.code,error.message))?;
        let UiCommandResult::Forge(ForgeAccountsResponse::ConnectToken(second))=result else{return Err("Missing second native actor receipt".into());};
        let repository=fixture.context().repository;
        bindings.push((repository.clone(),account.id.clone(),second.id));
        pool.call(THIS_DEVICE,ClientCall{command:UiCommand::Forge{request:ForgeAccountsRequest::BindRepository{repository:repository.clone(),account:account.id.clone()}},expected:None}).await.map_err(|error|format!("{}: {}",error.code,error.message))?;
        let mut review=fixture.review_handle();review.account=account.id.clone();
        contexts.push(json!({"machineId":THIS_DEVICE,"owner":ForgeReadOwner::Repository{repository,account:account.id},"selection":{"review":review},"provider":fixture.origin.provider}));
    }
    let listener=TcpListener::bind("127.0.0.1:0").await?;
    let capability=format!("{}{}",uuid::Uuid::new_v4().simple(),uuid::Uuid::new_v4().simple());
    let manifest=json!({"bridge":format!("http://{}",listener.local_addr()?),"root":root,"contexts":contexts,"server_binary":server});
    std::fs::write(output.join("fixture.json"),serde_json::to_vec_pretty(&json!({"manifest":manifest,"capability":capability}))?)?;
    noli_platform::fs::set_private(output.join("fixture.json"))?;
    let bridge=Arc::new(Bridge{pool,events:events_tx,manifest,capability,stop:CancellationToken::new(),bindings,providers:providers.into_iter().collect(),
        delivery:parking_lot::Mutex::new(Delivery::default()),delivery_changed:Notify::new(),pull:tokio::sync::Mutex::new(()),ci_permissions:parking_lot::Mutex::new(None),ci_repository_status:parking_lot::Mutex::new(None)});
    let app=Router::new().route("/invoke",post(invoke).options(||async{StatusCode::NO_CONTENT})).route("/events",get(events)).layer(middleware::from_fn_with_state(bridge.clone(),boundary)).with_state(bridge.clone());
    println!("CI_UI_FIXTURE_READY {}",bridge.manifest["bridge"].as_str().unwrap());
    let stop=bridge.stop.clone();
    let serving=async { axum::serve(listener,app).with_graceful_shutdown(stop.cancelled_owned()).await };
    tokio::pin!(serving);
    let finished=tokio::select! {
        result=&mut serving=>Some(result),
        _=tokio::signal::ctrl_c()=>None,
        _=bridge.stop.cancelled()=>None,
    };
    bridge.stop.cancel(); bridge.delivery.lock().release_all("cancelled");
    bridge.pool.detach("main");
    // Drain actual HTTP handlers before shutting down the owned Pool. A timeout
    // remains an error even if Pool cleanup subsequently succeeds.
    let drained=match finished {
        Some(result)=>result.map_err(|_|"Private HTTP server failed"),
        None=>match tokio::time::timeout(Duration::from_secs(10),&mut serving).await {
            Ok(result)=>result.map_err(|_|"Private HTTP server failed"),
            Err(_)=>Err("Private HTTP drain timed out"),
        },
    };
    tokio::time::timeout(Duration::from_secs(45),bridge.pool.shutdown()).await.map_err(|_|"Private Pool shutdown timed out")?;
    drained?;
    Ok(())
}
