//! Versioned native reads retain bounded immutable JSON, never provider authority.
use std::{collections::VecDeque, sync::Arc, time::{Duration, Instant}};
use noli_core::BindingId;
use noli_protocol::{NativeRequester, NativeSessionId, ThreadControlRequest};
use noli_ui_api::{ForgeReadOwner, ForgeReadToolIntent, ForgeReadToolPage, ForgeReadToolRequest,
    ForgeCiDataRequest, ForgeCiDataAction, ForgeReadContentClass, ForgeDistributionRead, ForgeMutationOwner};
use tokio_util::sync::CancellationToken;
use super::{forge_reads::ForgeReadAuthority, Failure, Result, Runtime, Supervisor};

const MAX_DOCUMENT_BYTES: usize = 4 * 1024 * 1024;
const MAX_RETAINED_BYTES: usize = 8 * 1024 * 1024;
const MAX_CURSORS: usize = 32;
const CURSOR_LIFETIME: Duration = Duration::from_secs(300);

enum ReadAuthority {
    Repository { read_owner: ForgeReadOwner, authority: ForgeReadAuthority, lease: crate::forge_accounts::ForgeCacheLease,
        proxy: Option<super::forge_proxy::ForgeProxyReadGuard> },
    TaskSnapshot(super::task_snapshots::TaskSnapshotReadGuard),
    Watch(super::task_watchers::TaskWatchReadGuard),
    ReleaseFiles(super::forge_releases::NativeReleaseFilesReadGuard),
    ReleaseDownload(super::forge_releases::NativeReleaseDownloadReadGuard),
    Attestations(super::forge_attestations::NativeAttestationReadGuard),
    Proxy(super::forge_proxy::ForgeProxyReadGuard),
    /// Cursor-store regressions need a retained document without provider authority.
    #[cfg(test)]
    Fixture,
}
struct Document {
    native_session: NativeSessionId,
    owner: (BindingId, i64),
    authority: ReadAuthority,
    consent: Option<String>,
    content: String,
    expires: Instant,
}
#[derive(serde::Serialize)]
struct PeerIssues<'a> {
    source: &'static str,
    context: &'a noli_ui_api::ForgeCacheContext,
    data: &'a noli_ui_api::ForgeIssueData,
}
/// A cursor belongs to the agent that started the read: the main agent, one
/// subagent or the advisor. Others in the same session cannot continue it.
struct Cursor { token: String, document: Arc<Document>, offset: usize, requester: Option<NativeRequester> }
#[derive(Default)]
pub(super) struct ReadCursors { entries: VecDeque<Cursor> }
impl ReadCursors {
    fn prune(&mut self, session: &NativeSessionId, owner: &(BindingId, i64)) {
        self.entries.retain(|entry| entry.document.expires > Instant::now()
            && entry.document.native_session == *session && entry.document.owner == *owner);
    }
    fn get(&self, token: &str, requester: Option<&NativeRequester>) -> Result<(Arc<Document>, usize)> {
        self.entries.iter().find(|entry| entry.token == token && entry.requester.as_ref() == requester)
            .map(|entry| (entry.document.clone(), entry.offset))
            .ok_or_else(|| Failure::input("forge_cursor_expired", "The cursor is unknown, expired or belongs to another native session or agent. Start a fresh read."))
    }
    fn insert(&mut self, token: String, document: Arc<Document>, offset: usize, requester: Option<NativeRequester>) {
        // Charge each entry for the full document. This conservative bound remains valid
        // when many cursors share one allocation, without unbounded accounting metadata.
        while self.entries.len() >= MAX_CURSORS || self.entries.iter().map(|entry| entry.document.content.len()).sum::<usize>() + document.content.len() > MAX_RETAINED_BYTES {
            self.entries.pop_front();
        }
        self.entries.push_back(Cursor { token, document, offset, requester });
    }
}

fn cancelled(cancel: &CancellationToken) -> Result<()> {
    if cancel.is_cancelled() { return Err(Failure::conflict("forge_read_cancelled", "Native forge read cancelled.")); }
    Ok(())
}

fn page(content: &str, offset: usize, budget: usize, token: &str) -> Result<(ForgeReadToolPage, usize)> {
    if offset >= content.len() || !content.is_char_boundary(offset) {
        return Err(Failure::input("forge_cursor_invalid", "The cursor does not identify a valid document position."));
    }
    let mut page = ForgeReadToolPage { version: 1, trust: "untrusted_provider_content".into(),
        encoding: "application/json; utf-8; concatenate".into(), offset, total_bytes: content.len(),
        content: String::new(), next_cursor: Some(token.into()) };
    let overhead = serde_json::to_vec(&page).map_err(|_| Failure::input("forge_read_encoding", "Read cannot be encoded."))?.len();
    let available = budget.checked_sub(overhead).ok_or_else(|| Failure::input("forge_read_budget", "The read budget is too small."))?;
    let mut used = 0;
    let mut end = offset;
    for ch in content[offset..].chars() {
        // serde_json emits short escapes for these characters, six bytes for other
        // ASCII controls, and original UTF-8 for the rest. Include escaping in budget.
        let bytes = match ch { '"' | '\\' | '\n' | '\r' | '\t' | '\u{8}' | '\u{c}' => 2, ch if ch <= '\u{1f}' => 6, _ => ch.len_utf8() };
        if used + bytes > available { break; }
        used += bytes;
        end += ch.len_utf8();
    }
    if end == offset { return Err(Failure::input("forge_read_budget", "The read budget cannot fit the next character.")); }
    page.content = content[offset..end].into();
    if end == content.len() { page.next_cursor = None; }
    Ok((page, end))
}

impl Runtime {
    pub(super) fn native_forge_read(self: &Arc<Self>, thread: &str, sup: &Arc<Supervisor>,
        request: &ThreadControlRequest, owner: (BindingId, i64), cancel: &CancellationToken)
        -> impl Future<Output = Result<ForgeReadToolPage>> + Send {
        // Select this cold native command before allocating its provider state;
        // callers must not carry copies of the combined read-family future.
        Box::pin(self.native_forge_read_inner(thread, sup, request, owner, cancel))
    }

    async fn native_forge_read_inner(self: &Arc<Self>, thread: &str, sup: &Arc<Supervisor>,
        request: &ThreadControlRequest, owner: (BindingId, i64), cancel: &CancellationToken) -> Result<ForgeReadToolPage> {
        cancelled(cancel)?;
        let intent: ForgeReadToolRequest = serde_json::from_value(request.arguments.clone())
            .map_err(|error| Failure::input("forge_read_arguments", format!("Invalid forge read arguments: {error}")))?;
        let budget = intent.byte_budget().map_err(|message| Failure::input("forge_read_budget", message))?;
        let (document, offset) = match intent {
            ForgeReadToolRequest::Read { read: ForgeReadToolIntent::Issues(intent), .. } => {
                let (proxy, remote) = self.read_proxy_issues(thread, sup.clone(), &request.session, &intent.read, intent.offline, cancel).await?;
                let (authority, content) = if let Some(data) = remote {
                    let context = proxy.context().ok_or_else(|| Failure::internal("forge_proxy_context", "The peer response lacks its captured account context."))?;
                    let content = serde_json::to_string(&PeerIssues { source: "peer", context, data: &data })
                        .map_err(|_| Failure::input("forge_read_encoding", "The peer issue response cannot be encoded."))?;
                    (ReadAuthority::Proxy(proxy), content)
                } else {
                    let read_owner = ForgeReadOwner::Thread { thread_id: thread.into() };
                    let (authority, lease) = self.forge_cache_authority(&read_owner).await?;
                    proxy.ensure(intent.offline, cancel).await?;
                    let response = self.forge_issues_request(&read_owner, intent, cancel).await;
                    self.ensure_forge_cache_authority(&read_owner, &authority, &lease).await?;
                    proxy.ensure(false, cancel).await?;
                    cancelled(cancel)?;
                    let content = serde_json::to_string(&response?)
                        .map_err(|_| Failure::input("forge_read_encoding", "The native issue response cannot be encoded."))?;
                    (ReadAuthority::Repository { read_owner, authority, lease, proxy: Some(proxy) }, content)
                };
                (Arc::new(Document { native_session: request.session.clone(), owner: owner.clone(), authority,
                    consent: None, content, expires: Instant::now() + CURSOR_LIFETIME }), 0)
            },
            ForgeReadToolRequest::Read { read: ForgeReadToolIntent::ReleaseFiles {}, .. } => {
                let (files, guard) = self.native_release_files_read(thread, sup.clone(), &request.session, cancel).await?;
                let content = serde_json::to_string(&files)
                    .map_err(|_| Failure::input("forge_read_encoding", "Native selected-file metadata cannot be encoded."))?;
                (Arc::new(Document { native_session: request.session.clone(), owner: owner.clone(),
                    authority: ReadAuthority::ReleaseFiles(guard), consent: None,
                    content, expires: Instant::now() + CURSOR_LIFETIME }), 0)
            },
            ForgeReadToolRequest::Read { read: ForgeReadToolIntent::ReleaseDownload {tag,asset_id}, .. } => {
                let (file,guard)=self.native_release_download(thread,sup.clone(),&request.session,request.requester.as_ref(),&tag,&asset_id,cancel).await?;
                let content=serde_json::to_string(&file).map_err(|_|Failure::input("forge_read_encoding","Native download metadata cannot be encoded."))?;
                (Arc::new(Document {native_session:request.session.clone(),owner:owner.clone(),authority:ReadAuthority::ReleaseDownload(guard),consent:None,content,expires:Instant::now()+CURSOR_LIFETIME}),0)
            },
            ForgeReadToolRequest::Read { read: ForgeReadToolIntent::ReleaseFile {ticket,offset,length}, .. } => {
                let (file,guard)=self.native_release_file_read(thread,sup.clone(),&request.session,request.requester.as_ref(),&ticket,offset,length,cancel).await?;
                let content=serde_json::to_string(&file).map_err(|_|Failure::input("forge_read_encoding","Native download window cannot be encoded."))?;
                (Arc::new(Document {native_session:request.session.clone(),owner:owner.clone(),authority:ReadAuthority::ReleaseDownload(guard),consent:None,content,expires:Instant::now()+CURSOR_LIFETIME}),0)
            },
            ForgeReadToolRequest::Read { read: ForgeReadToolIntent::Attestations(intent), .. } => {
                let (response, guard) = self.native_attestations_read(thread, sup.clone(), &request.session, request.requester.as_ref(), intent, cancel).await?;
                let content = serde_json::to_string(&response)
                    .map_err(|_| Failure::input("forge_read_encoding", "Native attestation results cannot be encoded."))?;
                (Arc::new(Document { native_session: request.session.clone(), owner: owner.clone(),
                    authority: ReadAuthority::Attestations(guard), consent: None,
                    content, expires: Instant::now() + CURSOR_LIFETIME }), 0)
            },
            ForgeReadToolRequest::Read { read: ForgeReadToolIntent::TaskSnapshot { attempt_id, sequence }, .. } => {
                let (snapshot, guard) = self.task_snapshot_read_scoped(thread, &attempt_id, sequence, cancel).await?;
                let content = serde_json::to_string(&snapshot)
                    .map_err(|_| Failure::input("forge_read_encoding", "The native snapshot cannot be encoded."))?;
                (Arc::new(Document { native_session: request.session.clone(), owner: owner.clone(),
                    authority: ReadAuthority::TaskSnapshot(guard), consent: None,
                    content, expires: Instant::now() + CURSOR_LIFETIME }), 0)
            },
            ForgeReadToolRequest::Read { read: ForgeReadToolIntent::Watch { watch_id }, .. } => {
                let (target, guard) = self.task_watch_target_for_thread(thread, &watch_id, cancel).await?;
                let next_read = guard.snapshot_reference().map(|(attempt_id, sequence)|
                    ForgeReadToolIntent::TaskSnapshot { attempt_id, sequence });
                let (until,outcome)=guard.policy();
                let core=self.core().clone();
                let events=tokio::task::spawn_blocking(move||core.task_watch_events_for(&watch_id)).await
                    .map_err(|_|Failure::internal("forge_watch_read","Watch journal reader stopped."))??;
                let content = serde_json::to_string(&noli_ui_api::ForgeWatchReadResponse { target, next_read, until, outcome, events })
                    .map_err(|_| Failure::input("forge_read_encoding", "The native watch target cannot be encoded."))?;
                (Arc::new(Document { native_session: request.session.clone(), owner: owner.clone(),
                    authority: ReadAuthority::Watch(guard), consent: None,
                    content, expires: Instant::now() + CURSOR_LIFETIME }), 0)
            },
            ForgeReadToolRequest::Read { read, .. } => {
                let read_owner = ForgeReadOwner::Thread { thread_id: thread.into() };
                let (authority, lease) = self.forge_cache_authority(&read_owner).await?;
                let context = lease.context();
                let mut consent = None;
                let response: Result<String> = async { match read {
                    ForgeReadToolIntent::Review(intent) => serde_json::to_string(&self.forge_resources_request(thread, intent, cancel).await?),
                    ForgeReadToolIntent::Reviews(intent) => serde_json::to_string(&self.forge_reviews_request(&read_owner, intent, cancel).await?),
                    ForgeReadToolIntent::Ci(intent) => serde_json::to_string(&self.forge_ci_request(&read_owner, intent, cancel).await?),
                    ForgeReadToolIntent::CiActions(intent) => serde_json::to_string(&self.forge_ci_action_options_request(&read_owner, intent, cancel).await?),
                    ForgeReadToolIntent::Boards(intent) => serde_json::to_string(&self.forge_boards_request(&read_owner, intent, cancel).await?),
                    ForgeReadToolIntent::Metadata(intent) => serde_json::to_string(&self.forge_metadata_request(&read_owner, intent, cancel).await?),
                    ForgeReadToolIntent::Projects(intent) => serde_json::to_string(&self.forge_projects_request(&read_owner, intent, cancel).await?),
                    ForgeReadToolIntent::Releases(intent) => serde_json::to_string(&self.forge_releases_request(&read_owner, intent, cancel).await?),
                    ForgeReadToolIntent::Variables(intent) => serde_json::to_string(&self.forge_variables_request(&read_owner, intent, cancel).await?),
                    ForgeReadToolIntent::RepositoryContent(intent) => {
                        let response = self.forge_repository_content_request(&read_owner, intent, cancel).await?;
                        tokio::task::spawn_blocking(move || serde_json::to_string(&response)).await
                            .map_err(|_| Failure::internal("forge_read_encoding", "Repository encoding worker stopped."))?
                    },
                    ForgeReadToolIntent::RepositoryDiscovery(intent) => {
                        let response = self.forge_repository_discovery_request(&read_owner, intent, cancel).await?;
                        tokio::task::spawn_blocking(move || serde_json::to_string(&response)).await
                            .map_err(|_| Failure::internal("forge_read_encoding", "Repository encoding worker stopped."))?
                    },
                    ForgeReadToolIntent::Caches(intent) => serde_json::to_string(&self.forge_ci_caches_request(&read_owner, intent, cancel).await?),
                    ForgeReadToolIntent::Distribution(intent) => {
                        let requester=match &request.requester {
                            Some(NativeRequester::Child {agent_id})=>Some(agent_id.clone()),
                            Some(NativeRequester::Advisor) if matches!(&intent,ForgeDistributionRead::Download {..})=>return Err(super::forge_status::read_only_requester()),
                            _=>None,
                        };
                        let principal=ForgeMutationOwner::Native {binding_id:owner.0.as_str().into(),native_session_id:request.session.as_str().into(),process_generation:owner.1,requester};
                        serde_json::to_string(&self.forge_distribution_request(&read_owner, &principal, intent, cancel).await?)
                    },
                    ForgeReadToolIntent::WorkItems(intent) => {
                        let service = self.forge_accounts();
                        let client = service.client_for_repository(&authority.repository).await.map_err(Failure::forge)?;
                        let data = noli_forge::work_items::read(&client, context, &intent, cancel).await;
                        client.ensure_current().await.map_err(Failure::forge)?;
                        let data=data.map_err(Failure::forge)?;
                        tokio::task::spawn_blocking(move||serde_json::to_string(&data)).await.map_err(|_|Failure::input("forge_read_encoding","The native work-item encoding worker stopped."))?
                    },
                    ForgeReadToolIntent::Log { selection, window } => {
                        consent = Some(self.native_ci_content_consent(thread, &request.session, &owner, context, &selection, &ForgeReadContentClass::Log).await?);
                        serde_json::to_string(&self.forge_ci_data_request(&read_owner, ForgeCiDataRequest { selection, action: ForgeCiDataAction::Log { window } }, cancel).await?)
                    },
                    ForgeReadToolIntent::Report { selection, artifact_id } => {
                        consent = Some(self.native_ci_content_consent(thread, &request.session, &owner, context, &selection,
                            &ForgeReadContentClass::Report { artifact_id: artifact_id.clone() }).await?);
                        let action = match artifact_id { Some(artifact_id) => ForgeCiDataAction::Junit { artifact_id }, None => ForgeCiDataAction::Reports };
                        serde_json::to_string(&self.forge_ci_data_request(&read_owner, ForgeCiDataRequest { selection, action }, cancel).await?)
                    },
                    ForgeReadToolIntent::Artifacts { selection } =>
                        serde_json::to_string(&self.forge_ci_data_request(&read_owner, ForgeCiDataRequest { selection, action: ForgeCiDataAction::Artifacts }, cancel).await?),
                    ForgeReadToolIntent::DownloadArtifact { selection, artifact_id } =>
                        serde_json::to_string(&self.forge_ci_data_request(&read_owner, ForgeCiDataRequest { selection, action: ForgeCiDataAction::DownloadArtifact { artifact_id } }, cancel).await?),
                    ForgeReadToolIntent::Issues(_) | ForgeReadToolIntent::TaskSnapshot { .. } | ForgeReadToolIntent::Watch { .. }
                        | ForgeReadToolIntent::ReleaseFiles {} | ForgeReadToolIntent::ReleaseDownload {..} | ForgeReadToolIntent::ReleaseFile {..}
                        | ForgeReadToolIntent::Attestations(_) => unreachable!("Scoped reads use their canonical owner and route authority above"),
                }.map_err(|_| Failure::input("forge_read_encoding", "The native read response cannot be encoded.")) }.await;
                // Currentness fences provider errors too, not just successful content.
                self.ensure_forge_cache_authority(&read_owner, &authority, &lease).await?;
                cancelled(cancel)?;
                let response = response?;
                (Arc::new(Document { native_session: request.session.clone(), owner: owner.clone(),
                    authority: ReadAuthority::Repository { read_owner, authority, lease, proxy: None }, consent,
                    content: response, expires: Instant::now() + CURSOR_LIFETIME }), 0)
            },
            ForgeReadToolRequest::Continue { cursor, .. } => {
                let mut state = sup.state.lock();
                state.forge_read_cursors.prune(&request.session, &owner);
                state.forge_read_cursors.get(&cursor, request.requester.as_ref())?
            },
        };
        if document.content.len() > MAX_DOCUMENT_BYTES { return Err(Failure::input("forge_read_too_large", "The native response exceeds 4 MiB. Select a narrower provider page or log range.")); }
        match &document.authority {
            ReadAuthority::Repository { read_owner, authority, lease, proxy } => {
                self.ensure_forge_cache_authority(read_owner, authority, lease).await?;
                if let Some(proxy) = proxy { proxy.ensure(false, cancel).await?; }
            },
            ReadAuthority::TaskSnapshot(guard) => self.ensure_task_snapshot_read_guard(thread, guard, cancel).await?,
            ReadAuthority::Watch(guard) => self.ensure_task_watch_read_guard(thread, guard, cancel).await?,
            ReadAuthority::ReleaseFiles(guard) => self.ensure_native_release_files_read(guard).await?,
            ReadAuthority::ReleaseDownload(guard) => self.ensure_native_release_download(guard).await?,
            ReadAuthority::Attestations(guard) => self.ensure_native_attestations_read(guard).await?,
            ReadAuthority::Proxy(guard) => guard.ensure(false, cancel).await?,
            #[cfg(test)]
            ReadAuthority::Fixture => {},
        }
        cancelled(cancel)?;
        if self.attachment_owner(thread, sup, &request.session)? != owner || document.expires <= Instant::now() {
            return Err(Failure::conflict("forge_cursor_revoked", "The native read session or cursor expired."));
        }
        let token = uuid::Uuid::new_v4().to_string();
        let (page, next) = page(&document.content, offset, budget, &token)?;
        {
            let mut state = sup.state.lock();
            if let Some(consent) = &document.consent {
                let ReadAuthority::Repository { lease, .. } = &document.authority else {
                    return Err(Failure::internal("forge_read_consent_scope", "CI consent requires its captured repository lease."));
                };
                let bytes = serde_json::to_vec(&page).map_err(|_| Failure::input("forge_read_encoding", "Read cannot be encoded."))?.len();
                state.forge_read_grants.consume(consent, &request.session, &owner, lease.context(), bytes)?;
            }
            if page.next_cursor.is_some() {
                state.forge_read_cursors.prune(&request.session, &owner);
                state.forge_read_cursors.insert(token, document, next, request.requester.clone());
            }
        }
        Ok(page)
    }

    pub(super) fn consume_forge_read(self: &Arc<Self>, thread: &str, sup: &Supervisor, request: &ThreadControlRequest) {
        let cancellation = CancellationToken::new();
        // Capture the emitting supervisor, never create or adopt a replacement while
        // accepting a callback. Retained file/proxy guards use its weak authority.
        let supervisor = self.sessions.lock().get(thread).filter(|current| std::ptr::eq(current.as_ref(), sup)).cloned();
        let owner = supervisor.as_ref().ok_or_else(|| Failure::conflict("session_changed", "The requesting native supervisor is no longer current."))
            .and_then(|_| self.attachment_owner(thread, sup, &request.session)).and_then(|owner| {
            let mut state = sup.state.lock();
            if state.reference_calls.len() >= 16 || state.reference_calls.contains_key(&request.id) {
                return Err(Failure::conflict("forge_reads_busy", "Too many pending scoped reads."));
            }
            state.reference_calls.insert(request.id.clone(), (request.session.clone(), owner.1, cancellation.clone()));
            Ok(owner)
        });
        let accepted_generation = owner.as_ref().ok().map(|owner| owner.1);
        let runtime = self.clone();
        let thread = thread.to_owned(); let request = request.clone();
        tokio::spawn(async move {
            let result = async {
                let supervisor = supervisor.as_ref().ok_or_else(|| Failure::conflict("session_changed", "The requesting native supervisor is no longer current."))?;
                let owner = owner?;
                let response = runtime.native_forge_read(&thread, &supervisor, &request, owner.clone(), &cancellation).await;
                // Fence errors as well as successful content after every asynchronous path.
                if runtime.attachment_owner(&thread, &supervisor, &request.session)? != owner {
                    return Err(Failure::conflict("session_changed", "The requesting native session changed."));
                }
                cancelled(&cancellation)?;
                serde_json::to_value(response?).map_err(|_| Failure::input("forge_read_encoding", "Read cannot be encoded."))
            }.await;
            let Some(supervisor) = supervisor else { return; };
            {
                let mut state = supervisor.state.lock();
                if state.reference_calls.get(&request.id).is_some_and(|(session, generation, _)| session == &request.session && Some(*generation) == accepted_generation) {
                    state.reference_calls.remove(&request.id);
                }
            }
            let (result, is_error) = match result {
                Ok(value) => (value, false),
                Err(error) => (serde_json::json!({"status":"error", "error":error.to_ui(&request.id)}), true),
            };
            let _ = supervisor.agent.execute(noli_protocol::Operation::ThreadControlReply {
                request_id: request.id, session: request.session, result, is_error,
            }).await;
        });
    }
}

#[cfg(test)]
#[path = "forge_read_tools_tests.rs"]
mod tests;
