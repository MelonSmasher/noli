//! Native replacements for review CLI consumers. No provider discovery or account guessing.
use noli_forge::{ChangeKey, ForgeError};
use noli_ui_api as ui;
use tokio_util::sync::CancellationToken;
use crate::{forge_accounts::AuthorizedForgeClient, runtime::{Failure, Result, Runtime}};

fn changed() -> Failure { Failure::conflict("forge_context_changed", "The repository source or acting account changed. Refresh and try again.") }

pub(crate) fn forge_error(error: Failure) -> ForgeError {
    let error = error.to_ui("forge");
    match error.code.as_str() {
        "forge_auth" | "forge_actor_missing" => ForgeError::Auth(error.message),
        "forge_permission_denied" => ForgeError::PermissionDenied(error.message),
        "forge_rate_limited" => ForgeError::RateLimited { message: error.message,
            retry_after_ms: match error.retry { ui::Retry::After { ms } => Some(ms), _ => None } },
        "forge_not_found" => ForgeError::NotFound(error.message),
        "forge_unsupported" => ForgeError::Unsupported(error.message),
        "forge_merge_already_merged" => ForgeError::MergeState(noli_forge::merge::MergeState::Merged),
        "forge_merge_closed" => ForgeError::MergeState(noli_forge::merge::MergeState::Closed),
        "forge_merge_draft" => ForgeError::MergeState(noli_forge::merge::MergeState::Draft),
        "forge_merge_calculating" => ForgeError::MergeState(noli_forge::merge::MergeState::Calculating),
        "forge_merge_state_unknown" => ForgeError::MergeState(noli_forge::merge::MergeState::Unknown),
        "forge_conflict" | "forge_context_changed" => ForgeError::Conflict(error.message),
        "cancelled" => ForgeError::Cancelled(error.message),
        "forge_unavailable" => ForgeError::Unavailable(error.message),
        _ => ForgeError::Failed(error.message),
    }
}

impl Runtime {
    pub(crate) async fn native_change_client(&self, identity: &ui::RepositoryIdentity)
        -> Result<(AuthorizedForgeClient, ui::ForgeCacheContext)> {
        let repository = identity.repository_ref().ok_or_else(|| Failure::forge(ForgeError::Auth("Connect account in Forge settings before reading this repository.".into())))?;
        let known = self.core().forge_repository(&repository)?.ok_or_else(changed)?;
        if known.path != identity.path || identity.web_url.as_deref() != Some(known.web_url.as_str()) { return Err(changed()); }
        let client = self.forge_accounts().client_for_repository(&repository).await.map_err(Failure::forge)?;
        let context = client.cache_context(&repository).await.map_err(Failure::forge)?;
        if self.core().forge_repository(&repository)?.as_ref() != Some(&known) { return Err(changed()); }
        Ok((client, context))
    }

    /// Keys remain historical display locators. Only a live configured source can
    /// turn one into a stable repository plus its selected native actor.
    pub(crate) async fn native_change_identity(&self, thread: &str, key: &ChangeKey) -> Result<ui::RepositoryIdentity> {
        let before = self.summary(thread)?;
        let matches = |identity: &ui::RepositoryIdentity| identity.forge == Some(key.forge)
            && identity.host.eq_ignore_ascii_case(&key.host) && (identity.path.eq_ignore_ascii_case(&key.repository)
                || identity.web_url.as_deref().and_then(noli_forge::parse_remote_url).is_some_and(|url| url.path.eq_ignore_ascii_case(&key.repository)));
        if let Some(branch) = crate::workspace::current_branch(&self.host, &before.workspace.path).await?
            && let Ok(context) = self.discover_current_forge_context(before.project_id.as_deref(), &before.workspace.path, &branch).await {
            if let Some(identity) = std::iter::once(context.target).chain(context.candidates).find(&matches) {
                let after = self.summary(thread)?;
                if before.project_id != after.project_id || before.workspace.path != after.workspace.path { return Err(changed()); }
                return Ok(identity);
            }
        }
        for project in self.core().list_projects()? {
            if project.repository.as_ref().is_none_or(|identity| !matches(identity)) { continue; }
            if let Some(identity) = self.discover_forge_repository(&project.id, &project.path).await?
                && matches(&identity) {
                let after = self.summary(thread)?;
                if before.project_id != after.project_id || before.workspace.path != after.workspace.path { return Err(changed()); }
                return Ok(identity);
            }
        }
        Err(Failure::forge(ForgeError::Auth("Connect this review's repository and select its account in Forge settings.".into())))
    }

    pub(crate) async fn native_fetch_change(&self, thread: &str, key: &ChangeKey,
        link: ui::ChangeLinkSource, now: i64, web_url: Option<&str>) -> Result<ui::ChangeRequest> {
        let before = self.summary(thread)?;
        let identity = self.native_change_identity(thread, key).await?;
        let (client, context) = self.native_change_client(&identity).await?;
        client.ensure_current().await.map_err(Failure::forge)?;
        if self.native_change_identity(thread, key).await? != identity { return Err(changed()); }
        let cancel = CancellationToken::new();
        let _cancel_on_drop = cancel.clone().drop_guard();
        let mut change = noli_forge::fetch_change(&client, &context, &identity, key, link, now, web_url, &cancel).await.map_err(Failure::forge)?;
        let owner = ui::ForgeReadOwner::Repository { repository: context.repository, account: context.account };
        change.checks = self.native_change_checks(&owner, &change).await?;
        client.ensure_current().await.map_err(Failure::forge)?;
        if self.native_change_identity(thread, key).await? != identity { return Err(changed()); }
        let after = self.summary(thread)?;
        if before.project_id != after.project_id || before.workspace.path != after.workspace.path { return Err(changed()); }
        Ok(change)
    }

    pub(crate) async fn record_created_review(&self, thread: &str, record: &ui::ForgeMutationRecord) -> Result<()> {
        if record.state != ui::ForgeMutationState::Acknowledged
            || !matches!(&record.identity.payload, ui::ForgeMutationPayload::CreateReview { .. })
            || record.identity.subject.thread_id() != Some(thread)
            || self.core().forge_mutation(&record.identity.operation_id)?.as_ref() != Some(record)
        { return Err(changed()); }
        let ui::ForgeMutationPrecondition::ReviewCreation { selection } = &record.identity.precondition else { return Err(changed()); };
        let cancel = CancellationToken::new();
        let _cancel_on_drop = cancel.clone().drop_guard();
        self.ensure_review_selection(thread, selection, &cancel).await?;
        let (client, context) = self.native_change_client(&selection.target).await?;
        if context != record.identity.context || client.acting_identity() != record.identity.actor { return Err(changed()); }
        let (change, handle) = noli_forge::fetch_created_change(&client, &context, &selection.target, &selection.head,
            record, crate::reactor::now_ms(), &cancel).await.map_err(Failure::forge)?;
        let id = noli_core::ThreadId::new(thread);
        let summary = self.summary(thread)?;
        let links = self.core().change_links(&id)?;
        let existing = links.iter().find(|link| link.forge == change.forge && link.host.eq_ignore_ascii_case(&change.host)
            && link.repository.eq_ignore_ascii_case(&change.repository) && link.number == change.number);
        // Reconciliation must never undo an explicit manual dismissal.
        if existing.is_some_and(|link| link.dismissed) { return Ok(()); }
        let head = self.core().observation_head(&id, summary.revision, None)?.ok_or_else(changed)?;
        client.ensure_current().await.map_err(Failure::forge)?;
        self.ensure_review_selection(thread, selection, &cancel).await?;
        if self.core().forge_mutation(&record.identity.operation_id)?.as_ref() != Some(record) { return Err(changed()); }
        let events = if existing.is_some_and(|link| link.link == ui::ChangeLinkSource::Manual) { Vec::new() } else {
            vec![noli_core::DecidedEvent::ChangeLinked { forge: change.forge, host: change.host.clone(), repository: change.repository.clone(),
                number: change.number, link: ui::ChangeLinkSource::Manual, url: Some(change.url.clone()) }]
        };
        self.core().apply_at_head(Some(&id), &noli_core::CommandId::new(format!("created-review:{}",record.identity.operation_id)),
            events, Vec::new(), Some(head))?;
        self.core().record_change_snapshot(&id, &change)?;
        let _ = self.task_watch_install_created_review(thread, handle, &context)?;
        self.reactor.observed_change(self, &change)?;
        self.reactor.request_fresh(thread);
        Ok(())
    }
}
