//! Issue collections use the shared native account lease and disposable cache.
use std::sync::Arc;
use noli_forge::{ForgeError, forge_issues};
use noli_ui_api::{ForgeCacheContext, ForgeIssueData, ForgeIssueRead, ForgeIssuesRequest, ForgeIssuesResponse, ForgeReadOwner, ForgeValidators};
use tokio_util::sync::CancellationToken;
use crate::runtime::{Failure, Result, Runtime};

fn cancelled(cancel: &CancellationToken) -> Result<()> {
    if cancel.is_cancelled() { return Err(Failure::forge(ForgeError::Cancelled("Issue read cancelled.".into()))); }
    Ok(())
}
fn validate_read(context: &ForgeCacheContext, read: &ForgeIssueRead) -> Result<()> {
    match read {
        ForgeIssueRead::Incidents {read:noli_ui_api::ForgeIncidentRead::List {state,search,page}} => {
            if !["all","opened","closed"].contains(&state.as_str()) || search.len() > 1024 || !(1..=20).contains(page) {return Err(Failure::input("forge_incident_filters","Incident filters or pagination exceed their bounds."));}
        },
        ForgeIssueRead::Incidents {read:noli_ui_api::ForgeIncidentRead::Detail {handle}} | ForgeIssueRead::GitlabFields {handle} => {
            handle.validate_for(context).map_err(|message|Failure::input("forge_issue_handle",message))?;
        },
        ForgeIssueRead::List { query, page } => {
            query.validate().map_err(|message| Failure::input("forge_issue_filters",message))?;
            if !(1..=20).contains(page) { return Err(Failure::input("forge_issue_page","Choose a page between 1 and 20.")); }
        },
        ForgeIssueRead::Detail { handle } | ForgeIssueRead::Lifecycle { handle } | ForgeIssueRead::GithubMetadata {handle} | ForgeIssueRead::Timeline { handle, .. } | ForgeIssueRead::Relations { handle, .. } => {
            handle.validate_for(context).map_err(|message| Failure::input("forge_issue_handle",message))?;
        },
        _ => {},
    }
    Ok(())
}
impl Runtime {
    pub(crate) async fn forge_issues_request(self: &Arc<Self>, owner: &ForgeReadOwner, request: ForgeIssuesRequest, cancel: &CancellationToken) -> Result<ForgeIssuesResponse> {
        self.forge_issues_request_with_priority(owner,request,noli_forge::transport::Priority::Interactive,cancel).await
    }
    /// Callers hold only this pinned allocation. Dispatcher observation awaits issue reads
    /// at several sites below the drive/drain chain; constructing the read's provider,
    /// cache and authority state inline at each site multiplied unoptimized poll frames
    /// until the dispatcher exhausted a default 2 MiB thread stack.
    pub(crate) fn forge_issues_request_with_priority<'a>(self: &'a Arc<Self>, owner: &'a ForgeReadOwner, request: ForgeIssuesRequest, priority: noli_forge::transport::Priority, cancel: &'a CancellationToken) -> impl Future<Output = Result<ForgeIssuesResponse>> + 'a {
        Box::pin(self.forge_issues_read(owner, request, priority, cancel))
    }
    async fn forge_issues_read(self: &Arc<Self>, owner: &ForgeReadOwner, request: ForgeIssuesRequest, priority: noli_forge::transport::Priority, cancel: &CancellationToken) -> Result<ForgeIssuesResponse> {
        cancelled(cancel)?;
        if request.offline {
            let (authority, lease) = self.forge_cache_authority(owner).await?;
            let context = lease.context();
            validate_read(context, &request.read)?;
            let key = format!("issues:{}",serde_json::to_string(&request.read).map_err(|_| Failure::input("forge_issue_key","Issue request cannot be encoded."))?);
            let mut snapshot = self.forge_accounts().resource_cache().read_collection::<ForgeIssueData>(context,&key,true)?
                .ok_or_else(|| Failure::forge(ForgeError::NotFound("No cached issue observation exists for this account and repository.".into())))?;
            forge_issues::validate_data(context,&request.read,&snapshot.data).map_err(Failure::forge)?;
            if matches!(&context.repository.id, noli_ui_api::StableRepositoryId::Gitlab { .. }) {
                if let ForgeIssueData::Relations(relations) = &mut snapshot.data {
                    match lease.verified_gitlab_api_scope().map_err(Failure::forge)? {
                        None => relations.write_permission = noli_ui_api::ForgeAccountPermission::Unknown { reason: "This credential's API scope is not verified.".into() },
                        Some(false) => relations.write_permission = noli_ui_api::ForgeAccountPermission::Denied { reason: "This credential cannot write through the GitLab API.".into() },
                        Some(true) => {},
                    }
                }
            }
            self.ensure_forge_cache_authority(owner,&authority,&lease).await?;
            cancelled(cancel)?;
            return Ok(ForgeIssuesResponse {owner:owner.clone(),context:context.clone(),snapshot});
        }
        let authority = self.forge_read_authority_with_priority(owner,priority,cancel).await?;
        let service = self.forge_accounts();
        let client = service.client_for_repository_with_priority(&authority.repository,priority,cancel).await.map_err(Failure::forge)?;
        let context = client.cache_context(&authority.repository).await.map_err(Failure::forge)?;
        validate_read(&context, &request.read)?;
        let key = format!("issues:{}",serde_json::to_string(&request.read).map_err(|_| Failure::input("forge_issue_key","Issue request cannot be encoded."))?);
        let cache = service.resource_cache();
        let tickets = match &request.read {
            ForgeIssueRead::Detail { handle } => self.task_snapshot_capture_for_issue(handle, &context)?,
            _ => Vec::new(),
        };
        let reader=crate::runtime::forge_reads::PriorityRequester::new(&client,priority);
        let fetched = forge_issues::read(&reader,&context,&request.read,cancel).await;
        self.ensure_forge_read_authority_with_priority(owner,&authority,priority,cancel).await?;
        client.ensure_current().await.map_err(Failure::forge)?;
        cancelled(cancel)?;
        if let Ok(data) = &fetched { forge_issues::validate_data(&context,&request.read,data).map_err(Failure::forge)?; }
        self.task_snapshot_observe_issue_read(tickets,&fetched,crate::reactor::now_ms())?;
        let data = fetched.map_err(Failure::forge)?;
        let snapshot = cache.store_collection(&context,&key,data,crate::reactor::now_ms(),ForgeValidators::default())?;
        forge_issues::validate_data(&context,&request.read,&snapshot.data).map_err(Failure::forge)?;
        self.ensure_forge_read_authority_with_priority(owner,&authority,priority,cancel).await?;
        client.ensure_current().await.map_err(Failure::forge)?;
        cancelled(cancel)?;
        Ok(ForgeIssuesResponse { owner:owner.clone(),context,snapshot })
    }
}
