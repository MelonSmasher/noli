//! Target-issued, conversation-scoped read authority. No application tunnel or client relay.
use super::*;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
use tokio_util::sync::CancellationToken;

const MAX_RESPONSE: usize = p::MAX_PROMPT_BYTES;
const PENDING_LIFETIME_MS: i64 = 10 * 60 * 1000;

pub(super) struct ReadTransfer {
    peer: String,
    before: Option<String>,
    limit: Option<u32>,
    bytes: Arc<Vec<u8>>,
    expires: std::time::Instant,
}

#[cfg(test)]
pub(super) struct ReadGate {
    pub entered: tokio::sync::Notify,
    pub release: tokio::sync::Semaphore,
}

const CHUNK_CURSOR_PREFIX: &str = "noli-history-transfer-v1:";
#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct ChunkCursor { before: Option<String>, offset: usize, digest: Option<String> }

pub(super) fn chunk_cursor(before: Option<String>, offset: usize, digest: Option<String>) -> Result<String> {
    let cursor = format!("{CHUNK_CURSOR_PREFIX}{}",serde_json::to_string(&ChunkCursor { before,offset,digest }).map_err(|_| denied())?);
    if cursor.len() > 4096 { return Err(Failure::input("context.limit","History transfer cursor is too large.")); }
    Ok(cursor)
}

#[derive(Debug, Deserialize, Serialize)]
#[serde(tag = "op", rename_all = "snake_case", deny_unknown_fields)]
enum ScopedRequest {
    Inspect { reference_id: String },
    Check { reference_id: String },
    Confirm { reference_id: String },
    Read { reference_id: String, before: Option<String>, limit: Option<u32> },
}
impl ScopedRequest {
    fn reference_id(&self) -> &str {
        match self { Self::Inspect { reference_id } | Self::Check { reference_id } | Self::Confirm { reference_id } | Self::Read { reference_id, .. } => reference_id }
    }
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct IngressRequest { peer_id: String, payload: ScopedRequest }
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ReadArguments { reference_id: String, before: Option<String>, limit: Option<u32> }

fn denied() -> Failure {
    Failure::other(ui::ErrorClass::Auth, "context.reference_required", "This live reference is not authorized for the current machines and owning conversation.")
}
fn valid_machine(value: &str) -> bool {
    value.len() == 64 && value.bytes().all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
}
fn bounded(value: Value) -> Result<Value> {
    if serde_json::to_vec(&value).map_err(|_| Failure::internal("context.encode", "Cannot encode referenced history."))?.len() > MAX_RESPONSE - 128 {
        return Err(Failure::input("context.bound", "Referenced history exceeds 30 MiB; request fewer items or use the captured excerpt."));
    }
    Ok(value)
}

struct ActiveRead<'a> { runtime: &'a Runtime, reference_id: String, cancellation: CancellationToken }
impl Drop for ActiveRead<'_> {
    fn drop(&mut self) {
        let mut reads = self.runtime.reference_reads.lock();
        if let Some(tokens) = reads.get_mut(&self.reference_id) {
            tokens.retain(|token| !token.is_cancelled());
            // Each invocation owns its token; cancellation marks it for removal.
            self.cancellation.cancel();
            tokens.retain(|token| !token.is_cancelled());
            if tokens.is_empty() { reads.remove(&self.reference_id); }
        }
    }
}

impl Runtime {
    pub(crate) async fn reference_mesh_status(&self) -> Result<noli_mesh::MeshStatus> {
        let client = self.native_mesh.lock().clone().ok_or_else(|| Failure::other(ui::ErrorClass::Capability, "context.mesh_unavailable", "This server has no scoped Mesh transport."))?;
        client.status().await.map_err(|_| Failure::other(ui::ErrorClass::Unavailable, "context.mesh_offline", "The scoped Mesh transport is unavailable."))
    }
    pub(super) async fn reference_machine(&self) -> String {
        self.reference_mesh_status().await.ok().filter(|status| valid_machine(&status.instance_id)).map_or_else(|| format!("local:{}", self.identity.server_id), |status| status.instance_id)
    }
    pub(super) async fn matches_local_machine(&self, machine: &str, server: &str) -> bool {
        server == self.identity.server_id && (machine == format!("local:{}", self.identity.server_id) || machine == self.reference_machine().await)
    }
    async fn scoped_call(&self, machine: &str, request: ScopedRequest) -> Result<Value> {
        if !valid_machine(machine) { return Err(Failure::other(ui::ErrorClass::Capability, "context.mesh_identity", "Remote live references require a persistent Mesh application identity.")); }
        let client = self.native_mesh.lock().clone().ok_or_else(|| Failure::other(ui::ErrorClass::Capability, "context.mesh_unavailable", "This server has no scoped Mesh transport."))?;
        let status = tokio::select! {
            _ = self.omp_setup.shutdown.cancelled() => return Err(Failure::other(ui::ErrorClass::Cancelled, "context.cancelled", "Server is stopping.")),
            status = tokio::time::timeout(Duration::from_secs(3), client.status()) => status.map_err(|_| Failure::other(ui::ErrorClass::Unavailable, "context.mesh_offline", "The scoped Mesh transport is unavailable."))?.map_err(|_| Failure::other(ui::ErrorClass::Unavailable, "context.mesh_offline", "The scoped Mesh transport is unavailable."))?,
        };
        if status.context_api < 1 { return Err(Failure::other(ui::ErrorClass::Capability, "context.mesh_version", "Update the packaged Mesh helper to use scoped thread references.")); }
        if status.state != "online" { return Err(Failure::other(ui::ErrorClass::Unavailable, "context.mesh_offline", "The scoped Mesh transport is offline.")); }
        let payload = serde_json::to_value(request).map_err(|_| Failure::internal("context.encode", "Cannot encode scoped request."))?;
        let response = tokio::select! {
            _ = self.omp_setup.shutdown.cancelled() => return Err(Failure::other(ui::ErrorClass::Cancelled, "context.cancelled", "Server is stopping.")),
            result = tokio::time::timeout(Duration::from_secs(10), client.context_request(machine, &payload)) => result.map_err(|_| Failure::other(ui::ErrorClass::Unavailable, "context.timeout", "The scoped Mesh request timed out."))?,
        };
        response.map_err(|error| match error {
            noli_mesh::MeshError::Rejected(message) if message == "context request denied" => denied(),
            _ => Failure::other(ui::ErrorClass::Unavailable, "context.source_offline", "The referenced server is offline or its scoped transport is unavailable."),
        })
    }
    pub(crate) async fn reference_prepare(self: &Arc<Self>, thread: &str) -> Result<ui::ReferenceDestination> {
        let sup = self.thread_supervisor(thread)?;
        let _action = Self::lock_settled(&sup).await;
        self.ensure_live(thread, &sup).await?;
        let binding = self.core.active_binding(&ThreadId::new(thread))?.ok_or_else(denied)?;
        let machine = self.reference_machine().await;
        Ok(ui::ReferenceDestination { server_id: self.identity.server_id.clone(), machine_id: machine, thread_id: thread.into(), binding_id: binding.id.to_string() })
    }
    pub(crate) async fn reference_delegate(self: &Arc<Self>, thread: &str, destination: ui::ReferenceDestination, controller: &str) -> Result<ui::ThreadReferenceGrant> {
        if [&destination.server_id, &destination.machine_id, &destination.thread_id, &destination.binding_id].iter().any(|value| value.is_empty() || value.len() > 256 || value.chars().any(char::is_control)) { return Err(denied()); }
        let source_id = ThreadId::new(thread);
        if self.core.thread_deleted(&source_id)? { return Err(denied()); }
        self.core.thread(&source_id)?;
        let binding = self.core.active_binding(&source_id)?.ok_or_else(|| Failure::input("context.binding", "Referenced thread has no conversation."))?;
        let machine = self.reference_machine().await;
        if destination.server_id == self.identity.server_id {
            if destination.machine_id != machine || self.core.active_binding(&ThreadId::new(&destination.thread_id))?.is_none_or(|binding| binding.id.as_str() != destination.binding_id) { return Err(denied()); }
        } else if !valid_machine(&machine) || !valid_machine(&destination.machine_id) {
            return Err(Failure::other(ui::ErrorClass::Capability, "context.mesh_identity", "Cross-server live references require Mesh on both servers."));
        }
        if destination.server_id != self.identity.server_id {
            let status = self.reference_mesh_status().await?;
            if status.context_api < 1 { return Err(Failure::other(ui::ErrorClass::Capability, "context.mesh_version", "Update the packaged Mesh helper before delegating cross-server references.")); }
            if status.state != "online" { return Err(Failure::other(ui::ErrorClass::Unavailable, "context.mesh_offline", "The scoped Mesh transport is offline.")); }
        }
        let controller_generation = if controller == "local" { String::new() } else {
            let generation = self.reference_mesh_status().await?.controllers.into_iter().find(|entry| entry.controller_id == controller).ok_or_else(denied)?.generation;
            if generation.is_empty() { return Err(Failure::other(ui::ErrorClass::Capability, "context.mesh_version", "Update the packaged Mesh helper before delegating references.")); }
            generation
        };
        let mut random = [0u8; 32];
        getrandom::fill(&mut random).map_err(|_| Failure::internal("context.random", "Cannot allocate a reference identifier."))?;
        const HEX: &[u8; 16] = b"0123456789abcdef";
        let mut reference_id = String::with_capacity(64);
        for byte in random { reference_id.push(HEX[(byte >> 4) as usize] as char); reference_id.push(HEX[(byte & 15) as usize] as char); }
        let grant = ui::ThreadReferenceGrant {
            reference_id,
            source: ui::ReferenceDestination { server_id: self.identity.server_id.clone(), machine_id: machine, thread_id: thread.into(), binding_id: binding.id.to_string() },
            destination, controller_id: controller.into(), controller_generation,
            expires_ms: crate::reactor::now_ms() + PENDING_LIFETIME_MS,
        };
        self.core.issue_reference(&grant)?;
        Ok(grant)
    }
    pub(crate) async fn reference_activate(self: &Arc<Self>, thread: &str, source_machine: &str, reference_id: &str) -> Result<ui::ThreadReferenceGrant> {
        let sup = self.thread_supervisor(thread)?;
        let _action = Self::lock_settled(&sup).await;
        let grant = if source_machine == self.reference_machine().await {
            self.core.reference_grant(reference_id, true)?.ok_or_else(denied)?
        } else {
            serde_json::from_value(self.scoped_call(source_machine, ScopedRequest::Inspect { reference_id: reference_id.into() }).await?).map_err(|_| denied())?
        };
        self.verify_destination(&grant, thread).await?;
        if grant.source.machine_id != source_machine { return Err(denied()); }
        self.core.import_reference(&grant)?;
        Ok(grant)
    }
    async fn verify_destination(&self, grant: &ui::ThreadReferenceGrant, thread: &str) -> Result<()> {
        let id = ThreadId::new(thread);
        if grant.destination.server_id != self.identity.server_id || !self.matches_local_machine(&grant.destination.machine_id, &grant.destination.server_id).await || grant.destination.thread_id != thread || self.core.thread_deleted(&id)? || self.core.active_binding(&id)?.is_none_or(|binding| binding.id.as_str() != grant.destination.binding_id) { return Err(denied()); }
        Ok(())
    }
    async fn verify_source(&self, reference_id: &str, peer: &str) -> Result<ui::ThreadReferenceGrant> {
        let (grant, revoked, _) = self.core.reference_status_record(reference_id, true)?.ok_or_else(denied)?;
        if revoked { return Err(denied()); }
        let source = ThreadId::new(&grant.source.thread_id);
        if grant.destination.machine_id != peer || grant.source.server_id != self.identity.server_id || !self.matches_local_machine(&grant.source.machine_id, &grant.source.server_id).await || self.core.thread_deleted(&source)? || self.core.active_binding(&source)?.is_none_or(|binding| binding.id.as_str() != grant.source.binding_id) { return Err(denied()); }
        if grant.controller_id != "local" {
            let current = self.reference_mesh_status().await?.controllers.into_iter().any(|controller| controller.controller_id == grant.controller_id && !controller.generation.is_empty() && controller.generation == grant.controller_generation);
            if !current { self.core.revoke_controller_references(&grant.controller_id)?; return Err(denied()); }
        }
        Ok(grant)
    }
    pub(crate) async fn reference_status(&self, thread: &str, reference_id: &str) -> Result<ui::ReferenceStatus> {
        use ui::ReferenceState as State;
        let imported = self.core.reference_status_record(reference_id, false)?;
        let issued = self.core.reference_status_record(reference_id, true)?;
        let (grant, revoked, activated, source_role) = if let Some((grant, revoked, active)) = imported.filter(|(grant, _, _)| grant.destination.thread_id == thread) {
            (grant, revoked, active, false)
        } else if let Some((grant, revoked, active)) = issued.filter(|(grant, _, _)| grant.source.thread_id == thread) {
            (grant, revoked, active, true)
        } else { return Err(denied()); };
        let state = if revoked { State::Revoked } else if !activated && grant.expires_ms <= crate::reactor::now_ms() && !source_role && !self.core.reference_pending(reference_id)? { State::Expired } else if source_role {
            match self.verify_source(reference_id, &grant.destination.machine_id).await {
                Err(Failure::Other { class: ui::ErrorClass::Unavailable, .. }) => State::Unavailable,
                Err(_) => State::Revoked,
                Ok(_) => match self.destination_check(&grant).await {
                    Ok(()) => State::Active,
                    Err(Failure::Other { class: ui::ErrorClass::Unavailable | ui::ErrorClass::Capability, .. }) => State::Unavailable,
                    Err(_) if activated => State::Revoked,
                    Err(_) if self.destination_pending(&grant).await => State::Pending,
                    Err(_) if grant.expires_ms <= crate::reactor::now_ms() => State::Expired,
                    Err(_) => State::Pending,
                },
            }
        } else if self.verify_destination(&grant, thread).await.is_err() { State::Revoked } else {
            let source = if grant.source.server_id == self.identity.server_id {
                self.verify_source(reference_id, &grant.destination.machine_id).await.map(|_| ())
            } else {
                self.scoped_call(&grant.source.machine_id, ScopedRequest::Inspect { reference_id: reference_id.into() }).await.map(|_| ())
            };
            match source {
                Err(Failure::Other { class: ui::ErrorClass::Unavailable | ui::ErrorClass::Capability, .. }) => State::Unavailable,
                Err(_) => State::Revoked,
                Ok(()) if self.core.reference_active(reference_id, &ThreadId::new(thread), &BindingId::new(&grant.destination.binding_id))? => State::Active,
                Ok(()) => State::Pending,
            }
        };
        Ok(ui::ReferenceStatus { state })
    }
    pub(crate) fn start_reference_maintenance(self: &Arc<Self>) {
        let runtime = self.clone();
        tokio::spawn(async move {
            loop {
                if runtime.omp_setup.shutdown.is_cancelled() { return; }
                if let Ok(grants) = runtime.core.pending_reference_confirmations() {
                    futures::stream::iter(grants).for_each_concurrent(4, |grant| {
                        let runtime = runtime.clone();
                        async move {
                            let confirmed = if grant.source.server_id == runtime.identity.server_id {
                                runtime.destination_check(&grant).await.is_ok() && runtime.core.confirm_reference(&grant.reference_id, true).is_ok()
                            } else {
                                runtime.scoped_call(&grant.source.machine_id, ScopedRequest::Confirm { reference_id: grant.reference_id.clone() }).await.is_ok_and(|value| value == json!({"confirmed":true}))
                            };
                            if confirmed { let _ = runtime.core.mark_reference_confirmed(&grant.reference_id); }
                        }
                    }).await;
                }
                if let Ok(grants) = runtime.core.expired_issued_references() {
                    futures::stream::iter(grants).for_each_concurrent(4, |grant| {
                        let runtime = runtime.clone();
                        async move {
                            let inactive = if grant.destination.server_id == runtime.identity.server_id {
                                runtime.core.reference_active(&grant.reference_id, &ThreadId::new(&grant.destination.thread_id), &BindingId::new(&grant.destination.binding_id)).is_ok_and(|active| !active)
                                    && runtime.core.reference_pending(&grant.reference_id).is_ok_and(|pending| !pending)
                            } else {
                                runtime.scoped_call(&grant.destination.machine_id, ScopedRequest::Check { reference_id: grant.reference_id.clone() }).await.is_ok_and(|value| value == json!({"active":false}))
                            };
                            if inactive { let _ = runtime.core.purge_unused_reference(&grant.reference_id); }
                        }
                    }).await;
                }
                tokio::select! { _ = runtime.omp_setup.shutdown.cancelled() => return, _ = tokio::time::sleep(Duration::from_secs(10)) => {} }
            }
        });
    }
    pub(crate) async fn reference_revoke(&self, thread: &str, reference_id: &str) -> Result<()> {
        let owns_source = self.core.reference_status_record(reference_id, true)?.is_some_and(|(grant, _, _)| grant.source.thread_id == thread);
        let owns_destination = self.core.reference_status_record(reference_id, false)?.is_some_and(|(grant, _, _)| grant.destination.thread_id == thread);
        if !owns_source && !owns_destination { return Err(denied()); }
        self.core.revoke_reference(reference_id, &ThreadId::new(thread))?;
        self.reference_transfers.lock().retain(|(reference,_),_| reference != reference_id);
        if let Some(reads) = self.reference_reads.lock().remove(reference_id) { for cancellation in reads { cancellation.cancel(); } }
        Ok(())
    }
    fn active_read(&self, reference_id: &str, cancellation: CancellationToken) -> Result<ActiveRead<'_>> {
        let cancellation = cancellation.child_token();
        let mut reads = self.reference_reads.lock();
        if reads.values().map(Vec::len).sum::<usize>() >= 64 { return Err(Failure::conflict("context.busy", "Too many active reference reads.")); }
        reads.entry(reference_id.into()).or_default().push(cancellation.clone());
        Ok(ActiveRead { runtime: self, reference_id: reference_id.into(), cancellation })
    }
    async fn destination_check(&self, grant: &ui::ThreadReferenceGrant) -> Result<()> {
        if grant.destination.server_id == self.identity.server_id {
            self.verify_destination(grant, &grant.destination.thread_id).await?;
            if !self.core.reference_active(&grant.reference_id, &ThreadId::new(&grant.destination.thread_id), &BindingId::new(&grant.destination.binding_id))? { return Err(denied()); }
        } else if self.scoped_call(&grant.destination.machine_id, ScopedRequest::Check { reference_id: grant.reference_id.clone() }).await? != json!({"active":true}) { return Err(denied()); }
        Ok(())
    }
    async fn destination_pending(&self, grant: &ui::ThreadReferenceGrant) -> bool {
        if grant.destination.server_id == self.identity.server_id {
            self.core.reference_pending(&grant.reference_id).unwrap_or(false)
        } else {
            self.scoped_call(&grant.destination.machine_id, ScopedRequest::Check { reference_id: grant.reference_id.clone() }).await.is_ok_and(|value| value == json!({"active":false,"pending":true}))
        }
    }
    async fn scoped_request(&self, peer: &str, request: ScopedRequest, cancellation: CancellationToken) -> Result<Value> {
        if !valid_machine(peer) || request.reference_id().len() != 64 { return Err(denied()); }
        match request {
            ScopedRequest::Inspect { reference_id } => {
                let grant = self.verify_source(&reference_id, peer).await?;
                if grant.expires_ms <= crate::reactor::now_ms() && !self.destination_pending(&grant).await {
                    self.destination_check(&grant).await?;
                    self.core.confirm_reference(&reference_id, true)?;
                }
                Ok(json!(grant))
            }
            ScopedRequest::Check { reference_id } => {
                let Some((grant, revoked, _)) = self.core.reference_status_record(&reference_id, false)? else { return Ok(json!({"active":false})); };
                if grant.source.machine_id != peer { return Err(denied()); }
                let active = !revoked && self.verify_destination(&grant, &grant.destination.thread_id).await.is_ok()
                    && self.core.reference_active(&reference_id, &ThreadId::new(&grant.destination.thread_id), &BindingId::new(&grant.destination.binding_id))?;
                if !active && !revoked && self.core.reference_pending(&reference_id)? {
                    Ok(json!({"active":false,"pending":true}))
                } else {
                    Ok(json!({"active":active}))
                }
            }
            ScopedRequest::Confirm { reference_id } => {
                let grant = self.verify_source(&reference_id, peer).await?;
                self.destination_check(&grant).await?;
                self.verify_source(&reference_id, peer).await?;
                self.core.confirm_reference(&reference_id, true)?;
                Ok(json!({"confirmed":true}))
            }
            ScopedRequest::Read { reference_id, before, limit } => {
                let Some(encoded) = before.as_deref().and_then(|cursor| cursor.strip_prefix(CHUNK_CURSOR_PREFIX)) else {
                    return self.source_read(peer,&reference_id,before.as_deref(),limit,cancellation).await;
                };
                let ChunkCursor { before,offset,digest } = serde_json::from_str(encoded).map_err(|_| denied())?;
                use base64::Engine;
                use sha2::Digest;
                if offset >= MAX_RESPONSE || offset % (72 << 10) != 0 || (offset > 0 && digest.is_none()) { return Err(denied()); }
                let grant = self.verify_source(&reference_id,peer).await?;
                self.destination_check(&grant).await?;
                let (bytes,actual) = if offset == 0 {
                    let value = self.source_read(peer,&reference_id,before.as_deref(),limit,cancellation.clone()).await?;
                    let bytes = Arc::new(serde_json::to_vec(&value).map_err(|_| denied())?);
                    let actual = format!("{:x}",sha2::Sha256::digest(bytes.as_slice()));
                    let mut transfers = self.reference_transfers.lock();
                    transfers.retain(|_,transfer| transfer.expires > std::time::Instant::now());
                    if transfers.len() >= 16 || transfers.values().map(|transfer| transfer.bytes.len()).sum::<usize>() + bytes.len() > 2 * MAX_RESPONSE { return Err(Failure::conflict("context.busy","Too many active history transfers.")); }
                    transfers.insert((reference_id.clone(),actual.clone()),ReadTransfer { peer:peer.into(),before:before.clone(),limit,bytes:bytes.clone(),expires:std::time::Instant::now()+Duration::from_secs(120) });
                    (bytes,actual)
                } else {
                    let actual = digest.ok_or_else(denied)?;
                    let mut transfers = self.reference_transfers.lock();
                    transfers.retain(|_,transfer| transfer.expires > std::time::Instant::now());
                    let transfer = transfers.get(&(reference_id.clone(),actual.clone())).ok_or_else(denied)?;
                    if transfer.peer != peer || transfer.before != before || transfer.limit != limit { return Err(denied()); }
                    (transfer.bytes.clone(),actual)
                };
                self.verify_source(&reference_id,peer).await?;
                if cancellation.is_cancelled() || offset >= bytes.len() { return Err(denied()); }
                let end = (offset + (72 << 10)).min(bytes.len());
                let result = json!({"digest":actual,"offset":offset,"total":bytes.len(),"data":base64::engine::general_purpose::STANDARD.encode(&bytes[offset..end])});
                if end == bytes.len() { self.reference_transfers.lock().remove(&(reference_id,actual)); }
                Ok(result)
            }
        }
    }
    #[allow(clippy::too_many_arguments)]
    async fn remote_read_chunks(&self, grant: &ui::ThreadReferenceGrant, thread: &str, sup: &Supervisor, session: &p::NativeSessionId, reference_id: &str, before: Option<String>, limit: Option<u32>, cancellation: CancellationToken) -> Result<Value> {
        use base64::Engine;
        use sha2::Digest;
        let owner = self.attachment_owner(thread,sup,session)?;
        let mut bytes = Vec::new();
        let mut digest: Option<String> = None;
        let mut expected_total = None;
        loop {
            self.verify_destination(grant,thread).await?;
            if cancellation.is_cancelled() || self.attachment_owner(thread,sup,session)? != owner || !self.core.reference_active(reference_id,&ThreadId::new(thread),&owner.0)? { return Err(denied()); }
            let value = tokio::select! { biased;
                _ = cancellation.cancelled() => return Err(denied()),
                value = self.scoped_call(&grant.source.machine_id,ScopedRequest::Read { reference_id:reference_id.into(),before:Some(chunk_cursor(before.clone(),bytes.len(),digest.clone())?),limit }) => value?,
            };
            let total = value.get("total").and_then(Value::as_u64).filter(|total| *total > 0 && *total <= MAX_RESPONSE as u64).ok_or_else(denied)? as usize;
            if expected_total.is_some_and(|expected| expected != total) { return Err(denied()); }
            expected_total = Some(total);
            let page_digest = value.get("digest").and_then(Value::as_str).filter(|digest| valid_machine(digest)).ok_or_else(denied)?;
            if value.get("offset").and_then(Value::as_u64) != Some(bytes.len() as u64) || digest.as_ref().is_some_and(|digest| digest != page_digest) { return Err(denied()); }
            let part = base64::engine::general_purpose::STANDARD.decode(value.get("data").and_then(Value::as_str).ok_or_else(denied)?).map_err(|_| denied())?;
            if part.is_empty() || part.len() > (72 << 10) || bytes.len()+part.len()>total { return Err(denied()); }
            if bytes.is_empty() { bytes.reserve_exact(total); }
            bytes.extend_from_slice(&part); digest = Some(page_digest.into());
            if bytes.len()==total {
                if format!("{:x}",sha2::Sha256::digest(&bytes)) != page_digest { return Err(denied()); }
                self.verify_destination(grant,thread).await?;
                return serde_json::from_slice(&bytes).map_err(|_| denied());
            }
            if part.len() != (72 << 10) { return Err(denied()); }
        }
    }

    async fn source_read(&self, peer: &str, reference_id: &str, before: Option<&str>, limit: Option<u32>, cancellation: CancellationToken) -> Result<Value> {
        let _active = self.active_read(reference_id, cancellation.clone())?;
        let cancellation = _active.cancellation.clone();
        let limit = limit.unwrap_or(20);
        if !(1..=50).contains(&limit) || before.is_some_and(|cursor| cursor.len() > 4096) { return Err(Failure::input("context.limit", "Read between 1 and 50 items with a bounded pagination cursor.")); }
        let work = async {
            let grant = self.verify_source(reference_id, peer).await?;
            self.destination_check(&grant).await?;
            self.core.confirm_reference(reference_id, true)?;
            #[cfg(test)]
            {
                let gate = self.reference_read_gate.lock().take();
                if let Some(gate) = gate {
                    gate.entered.notify_one();
                    let _permit = gate.release.acquire().await.map_err(|_| denied())?;
                }
            }
            let target = ThreadId::new(&grant.source.thread_id);
            let summary = self.core.thread(&target)?;
            let (items, before) = self.core.binding_history(&target, &BindingId::new(&grant.source.binding_id), before, limit)?;
            let value = bounded(json!({"thread":{"id":summary.id,"title":summary.title},"items":items,"before":before,"readOnly":true}))?;
            self.destination_check(&grant).await?;
            self.verify_source(reference_id, peer).await?;
            Ok(value)
        };
        let revoked = async {
            loop {
                tokio::time::sleep(Duration::from_millis(100)).await;
                if self.verify_source(reference_id, peer).await.is_err() { return; }
            }
        };
        tokio::select! { biased;
            _ = cancellation.cancelled() => Err(Failure::other(ui::ErrorClass::Cancelled, "context.cancelled", "Reference read was cancelled or revoked.")),
            _ = revoked => Err(denied()),
            result = tokio::time::timeout(Duration::from_secs(10), work) => result.map_err(|_| Failure::other(ui::ErrorClass::Unavailable, "context.timeout", "Reference read timed out."))?,
        }
    }
    pub(super) async fn read_reference(&self, thread: &str, sup: &Supervisor, request: &p::ThreadControlRequest, cancellation: CancellationToken) -> Result<Value> {
        let owner = self.attachment_owner(thread, sup, &request.session)?;
        let args: ReadArguments = serde_json::from_value(request.arguments.clone()).map_err(|_| Failure::input("context.arguments", "Specify reference_id and optional before/limit."))?;
        let grant = self.core.reference_grant(&args.reference_id, false)?.ok_or_else(denied)?;
        self.verify_destination(&grant, thread).await?;
        if !self.core.reference_active(&args.reference_id, &ThreadId::new(thread), &owner.0)? { return Err(denied()); }
        let _active = self.active_read(&args.reference_id, cancellation.clone())?;
        let cancellation = _active.cancellation.clone();
        let limit = args.limit.unwrap_or(20);
        if !(1..=50).contains(&limit) || args.before.as_ref().is_some_and(|before| before.len() > 4096) { return Err(Failure::input("context.limit", "Read between 1 and 50 items with a bounded pagination cursor.")); }
        let work = async {
            let value = if grant.source.server_id == self.identity.server_id {
                self.source_read(&grant.destination.machine_id, &args.reference_id, args.before.as_deref(), args.limit, cancellation.child_token()).await?
            } else {
                self.remote_read_chunks(&grant,thread,sup,&request.session,&args.reference_id,args.before,args.limit,cancellation.child_token()).await?
            };
            if self.attachment_owner(thread, sup, &request.session)? != owner || !self.core.reference_active(&args.reference_id, &ThreadId::new(thread), &owner.0)? { return Err(denied()); }
            self.verify_destination(&grant, thread).await?;
            bounded(value)
        };
        tokio::select! { biased;
            _ = cancellation.cancelled() => Err(Failure::other(ui::ErrorClass::Cancelled, "context.cancelled", "Reference read was cancelled or revoked.")),
            result = tokio::time::timeout(Duration::from_secs(120), work) => result.map_err(|_| Failure::other(ui::ErrorClass::Unavailable, "context.timeout", "Reference read timed out."))?,
        }
    }
    pub(super) fn consume_reference_read(self: &Arc<Self>, thread: &str, sup: &Supervisor, request: &p::ThreadControlRequest) {
        let owner = self.attachment_owner(thread, sup, &request.session);
        let cancellation = CancellationToken::new();
        let owner = owner.and_then(|owner| {
            let mut state = sup.state.lock();
            if state.reference_calls.len() >= 16 || state.reference_calls.contains_key(&request.id) { return Err(Failure::conflict("context.busy", "Too many pending reference requests.")); }
            state.reference_calls.insert(request.id.clone(), (request.session.clone(), owner.1, cancellation.clone()));
            Ok(owner)
        });
        let runtime = self.clone();
        let supervisor = self.supervisor(thread);
        let thread = thread.to_owned();
        let request = request.clone();
        tokio::spawn(async move {
            let result = match owner { Ok(_) => runtime.read_reference(&thread, &supervisor, &request, cancellation).await, Err(error) => Err(error) };
            supervisor.state.lock().reference_calls.remove(&request.id);
            let (result, is_error) = match result { Ok(value) => (value, false), Err(error) => (json!({"status":"error","message":error.to_string()}), true) };
            let _ = supervisor.agent.execute(Operation::ThreadControlReply { request_id: request.id, session: request.session, result, is_error }).await;
        });
    }
}

pub(crate) fn ingress_path(paths: &crate::paths::ServerPaths) -> PathBuf {
    paths.dir.join("mesh-ingress.sock.context")
}

/// Only the same-user helper may supply TLS identities; never interpret headers.
pub(crate) async fn serve_ingress(listener: crate::listener::UnixSocketListener, runtime: Arc<Runtime>, stop: CancellationToken) {
    use crate::listener::Listener;
    let mut listener = listener;
    let slots = Arc::new(tokio::sync::Semaphore::new(64));
    let Ok(own) = noli_platform::user::UserId::current() else { return };
    loop {
        let accepted = tokio::select! { _ = stop.cancelled() => return, accepted = listener.accept() => accepted };
        let Ok((mut stream, peer)) = accepted else { continue };
        if peer.user.as_ref() != Some(&own) { continue; }
        let Ok(slot) = slots.clone().try_acquire_owned() else { continue };
        let runtime = runtime.clone();
        let stop = stop.clone();
        tokio::spawn(async move {
            let _slot = slot;
            let cancellation = stop.child_token();
            let mut line = Vec::new();
            let mut reader = BufReader::new((&mut stream).take(32769));
            let request = tokio::time::timeout(Duration::from_secs(3), reader.read_until(b'\n', &mut line)).await;
            if !matches!(request, Ok(Ok(_))) || line.len() > 32768 || line.last() != Some(&b'\n') { return; }
            drop(reader);
            let Ok(request) = serde_json::from_slice::<IngressRequest>(&line) else { return };
            let reference_id = request.payload.reference_id().to_owned();
            let is_read = matches!(&request.payload, ScopedRequest::Read { .. });
            let active = if is_read { runtime.active_read(&reference_id, cancellation.clone()).ok() } else { None };
            if is_read && active.is_none() { return; }
            let cancellation = active.as_ref().map_or(cancellation, |active| active.cancellation.clone());
            let (mut input, mut output) = noli_platform::ipc::split(stream);
            let result = tokio::select! { biased;
                _ = cancellation.cancelled() => return,
                _ = input.read_u8() => { cancellation.cancel(); return; },
                result = tokio::time::timeout(Duration::from_secs(12), runtime.scoped_request(&request.peer_id, request.payload, cancellation.clone())) => result,
            };
            if is_read && matches!(&result, Ok(Ok(_))) && runtime.verify_source(&reference_id, &request.peer_id).await.is_err() { return; }
            let value = match result {
                Ok(Ok(value)) => json!({"ok":true,"value":value}),
                Ok(Err(Failure::Other { class: ui::ErrorClass::Unavailable | ui::ErrorClass::Capability, .. })) | Err(_) => json!({"ok":false,"error":"context request unavailable"}),
                _ => json!({"ok":false,"error":"context request denied"}),
            };
            let Ok(mut bytes) = serde_json::to_vec(&value) else { return };
            if bytes.len() > MAX_RESPONSE { return; }
            bytes.push(b'\n');
            let _ = tokio::select! { biased; _ = cancellation.cancelled() => Ok::<(), ()>(()), result = tokio::time::timeout(Duration::from_secs(2), output.write_all(&bytes)) => result.map(|_| ()).map_err(|_| ()) };
        });
    }
}

#[cfg(test)]
mod response_bound_tests {
    use super::*;
    #[test]
    fn screenshot_sized_scoped_history_fits_without_unbounding_transport() {
        let screenshot = "A".repeat((p::MAX_IMAGE_BYTES.div_ceil(3)) * 4);
        assert!(bounded(json!({"items":[{"data":screenshot}],"readOnly":true})).is_ok());
        assert!(bounded(json!({"data":"A".repeat(MAX_RESPONSE)})).is_err());
    }
}
