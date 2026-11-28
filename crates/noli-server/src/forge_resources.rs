//! Handle reads use the owning thread's native target and the selected account lease.
use std::sync::Arc;
use noli_forge::{ForgeError, resources::{self, ResourceFetch}};
use noli_ui_api::{ForgeRepositoryRef, ForgeResourcesRequest, ForgeResourcesResponse, ForgeValidators};
use tokio_util::sync::CancellationToken;
use crate::runtime::{Failure, Result, Runtime};

#[derive(PartialEq, Eq)]
struct ThreadAuthority {
    project: Option<String>,
    path: String,
    branch: Option<String>,
    repository: ForgeRepositoryRef,
}

impl Runtime {
    async fn resource_authority(&self, thread: &str) -> Result<ThreadAuthority> {
        let before = self.summary(thread)?;
        let git = self.workspace_git_state(thread).await?;
        let after = self.summary(thread)?;
        if before.project_id != after.project_id || before.workspace.path != after.workspace.path {
            return Err(Failure::conflict("forge_context_changed", "The owning thread's repository changed during the read."));
        }
        let repository = git.target.as_ref().and_then(|target| target.repository_ref())
            .ok_or_else(|| Failure::forge(ForgeError::Auth("Connect the owning thread's native review target and select its acting account in Noli Forge.".into())))?;
        Ok(ThreadAuthority { project: after.project_id, path: after.workspace.path, branch: git.branch, repository })
    }

    /// UI and authenticated model callbacks share this one read intent.
    pub async fn forge_resources_request(self: &Arc<Self>, thread: &str, request: ForgeResourcesRequest,
        cancel: &CancellationToken) -> Result<ForgeResourcesResponse> {
        self.forge_resources_request_with_priority(thread,request,noli_forge::transport::Priority::Interactive,cancel).await
    }
    pub(crate) async fn forge_resources_request_with_priority(self: &Arc<Self>, thread: &str, request: ForgeResourcesRequest,
        priority: noli_forge::transport::Priority, cancel: &CancellationToken) -> Result<ForgeResourcesResponse> {
        let authority = self.resource_authority(thread).await?;
        let service = self.forge_accounts();
        let client = service.client_for_repository_with_priority(&authority.repository,priority,cancel).await.map_err(Failure::forge)?;
        let context = client.cache_context(&authority.repository).await.map_err(Failure::forge)?;
        let reader=crate::runtime::forge_reads::PriorityRequester::new(&client,priority);
        let cache = service.resource_cache();
        client.ensure_current().await.map_err(Failure::forge)?;
        if cancel.is_cancelled() { return Err(Failure::forge(ForgeError::Cancelled("Forge read cancelled.".into()))); }
        let snapshot = match request {
            ForgeResourcesRequest::Read { handle, offline: true } => {
                resources::validate_handle(noli_forge::transport::ForgeRequester::origin(&client), &context, &handle).map_err(Failure::forge)?;
                cache.read(&context, &handle, true)?.ok_or_else(|| Failure::forge(ForgeError::NotFound("No cached observation exists for this actor and repository context.".into())))?
            },
            ForgeResourcesRequest::Read { handle, offline: false } => {
                let ticket = cache.conditional(&context, &handle)?;
                let empty = ForgeValidators::default();
                let validators = ticket.as_ref().map(|ticket| ticket.validators()).unwrap_or(&empty);
                let fetched = resources::read_review(&reader, &context, &handle, validators, cancel).await;
                self.ensure_resource_authority(thread, &authority).await?;
                client.ensure_current().await.map_err(Failure::forge)?;
                if cancel.is_cancelled() { return Err(Failure::forge(ForgeError::Cancelled("Forge read cancelled.".into()))); }
                match fetched.map_err(Failure::forge)? {
                    ResourceFetch::Modified { resource, validators, fetched_ms } => cache.store_200(&context, resource, fetched_ms, validators)?,
                    ResourceFetch::NotModified { checked_ms } => {
                        let ticket = ticket.ok_or_else(|| Failure::forge(ForgeError::Input("Conditional response has no exact cached body.".into())))?;
                        cache.confirm_304(&context, &handle, ticket, checked_ms)?
                    },
                }
            },
            ForgeResourcesRequest::ResolveReview { number } => {
                let fetched = resources::resolve_review(&reader, &context, &number, cancel).await;
                self.ensure_resource_authority(thread, &authority).await?;
                client.ensure_current().await.map_err(Failure::forge)?;
                if cancel.is_cancelled() { return Err(Failure::forge(ForgeError::Cancelled("Forge read cancelled.".into()))); }
                match fetched.map_err(Failure::forge)? {
                    ResourceFetch::Modified { resource, validators, fetched_ms } => cache.store_200(&context, resource, fetched_ms, validators)?,
                    ResourceFetch::NotModified { .. } => return Err(Failure::forge(ForgeError::Input("Review resolution requires a complete native body.".into()))),
                }
            },
        };
        self.ensure_resource_authority(thread, &authority).await?;
        client.ensure_current().await.map_err(Failure::forge)?;
        if cancel.is_cancelled() { return Err(Failure::forge(ForgeError::Cancelled("Forge read cancelled.".into()))); }
        let link = resources::resource_link(&context, &snapshot.resource.handle).map_err(Failure::forge)?;
        Ok(ForgeResourcesResponse { snapshot, link })
    }

    async fn ensure_resource_authority(&self, thread: &str, expected: &ThreadAuthority) -> Result<()> {
        if self.resource_authority(thread).await? != *expected {
            return Err(Failure::conflict("forge_context_changed", "The owning thread's native target changed during the read."));
        }
        Ok(())
    }

    // Advertised only after the native producer certifies main-only guard coverage.
    pub(super) fn consume_forge_resource(self: &Arc<Self>, thread: &str, sup: &crate::runtime::Supervisor,
        request: &noli_protocol::ThreadControlRequest) {
        let cancellation = CancellationToken::new();
        let owner = self.attachment_owner(thread, sup, &request.session).and_then(|owner| {
            let mut state = sup.state.lock();
            if state.reference_calls.len() >= 16 || state.reference_calls.contains_key(&request.id) {
                return Err(Failure::conflict("forge_reads_busy", "Too many pending scoped reads."));
            }
            state.reference_calls.insert(request.id.clone(), (request.session.clone(), owner.1, cancellation.clone()));
            Ok(owner)
        });
        let accepted_generation = owner.as_ref().ok().map(|owner| owner.1);
        let runtime = self.clone(); let supervisor = self.supervisor(thread);
        let thread = thread.to_owned(); let request = request.clone();
        tokio::spawn(async move {
            let result = async {
                let owner = owner?;
                let intent = serde_json::from_value::<ForgeResourcesRequest>(request.arguments.clone())
                    .map_err(|_| Failure::input("forge_arguments", "Provide a typed review resolution or resource handle read."))?;
                let response = runtime.forge_resources_request(&thread, intent, &cancellation).await;
                if runtime.attachment_owner(&thread, &supervisor, &request.session)? != owner {
                    return Err(Failure::conflict("session_changed", "The requesting session changed during the read."));
                }
                if cancellation.is_cancelled() { return Err(Failure::forge(ForgeError::Cancelled("Forge read cancelled.".into()))); }
                Ok(serde_json::json!({"trust":"untrusted_provider_content", "result":response?}))
            }.await;
            {
                let mut state = supervisor.state.lock();
                if state.reference_calls.get(&request.id).is_some_and(|(session, generation, _)|
                    session == &request.session && Some(*generation) == accepted_generation) {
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
