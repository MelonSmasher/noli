//! Draft persistence has no forge HTTP dependency. Online preview is explicit and read-only.
use std::sync::Arc;
use noli_forge::{ForgeError, issue_writes};
use noli_ui_api::*;
use tokio_util::sync::CancellationToken;
use crate::runtime::{Failure, Result, Runtime};

fn cancelled(cancel: &CancellationToken) -> Result<()> {
    if cancel.is_cancelled() { Err(Failure::forge(ForgeError::Cancelled("Issue authoring request cancelled.".into()))) } else { Ok(()) }
}
impl Runtime {
    pub(crate) async fn forge_issue_write_read(self: &Arc<Self>, owner: &ForgeReadOwner, target: ForgeResourceHandle, include_comments: bool, cancel: &CancellationToken) -> Result<ForgeIssueWriteReadResponse> {
        cancelled(cancel)?;
        let authority = self.forge_read_authority(owner).await?;
        let client = self.forge_accounts().client_for_repository(&authority.repository).await.map_err(Failure::forge)?;
        let context = client.cache_context(&authority.repository).await.map_err(Failure::forge)?;
        let snapshot = issue_writes::observe(&client,&context,&target,cancel).await.map_err(Failure::forge)?;
        let comments = if include_comments { Some(issue_writes::comments(&client,&context,&target,cancel).await.map_err(Failure::forge)?) } else { None };
        self.ensure_forge_read_authority(owner,&authority).await?;
        client.ensure_current().await.map_err(Failure::forge)?;
        cancelled(cancel)?;
        Ok(ForgeIssueWriteReadResponse {owner:owner.clone(),context,target,snapshot,comments})
    }
    pub(crate) async fn forge_issue_drafts_request(self: &Arc<Self>, owner: &ForgeReadOwner, request: ForgeIssueDraftRequest, cancel: &CancellationToken) -> Result<ForgeIssueDraftResponse> {
        cancelled(cancel)?;
        // Local project/remote association and explicit acting account, not a provider membership fetch.
        let authority = self.derive_forge_read_authority(owner).await?;
        let account = self.core().forge_account(&authority.binding.account)?.ok_or_else(|| Failure::input("issue_draft_account", "The draft account was removed."))?;
        let origin = self.core().forge_origin(&authority.repository.origin)?.ok_or_else(|| Failure::input("issue_draft_origin", "The draft forge origin was removed."))?;
        if account.origin != origin.id { return Err(Failure::input("issue_draft_account", "Draft account and origin do not match.")); }
        let context = ForgeCacheContext {repository:authority.repository.clone(),account:account.id,authorization_generation:account.authorization_generation,binding_generation:Some(authority.binding.generation),origin_revision:origin.revision,ca_policy:origin.ca_policy};
        if self.derive_forge_read_authority(owner).await? != authority { return Err(Failure::conflict("issue_draft_owner", "The selected repository or account changed.")); }
        cancelled(cancel)?;
        match request {
            ForgeIssueDraftRequest::Save {id,expected_revision,content} => Ok(ForgeIssueDraftResponse::Saved(self.core().save_forge_issue_draft(owner,&context,&id,expected_revision,content,crate::reactor::now_ms())?)),
            ForgeIssueDraftRequest::List {after} => Ok(ForgeIssueDraftResponse::List(self.core().list_forge_issue_drafts(owner,&context,after.as_deref())?)),
            ForgeIssueDraftRequest::Delete {id,expected_revision} => {
                self.core().delete_forge_issue_draft(owner,&context,&id,expected_revision)?;
                Ok(ForgeIssueDraftResponse::Deleted)
            },
            ForgeIssueDraftRequest::Rebase {id,expected_revision} => {
                let draft = self.core().forge_issue_draft(owner,&context,&id)?.filter(|draft| draft.revision == expected_revision).ok_or_else(|| Failure::conflict("issue_draft_changed", "The draft changed. Reload it before reviewing."))?;
                let (current, comments) = if matches!(draft.content.mutation,ForgeIssueMutation::Create {..}) {
                    // Reconnect still revalidates the live selected account before asking for approval.
                    self.forge_read_authority(owner).await?;
                    (None,None)
                } else {
                    let observed = self.forge_issue_write_read(owner,draft.content.target.clone(),matches!(draft.content.mutation,ForgeIssueMutation::EditOwnComment {..}),cancel).await?;
                    (Some(observed.snapshot),observed.comments)
                };
                let comment = match &draft.content.mutation {
                    ForgeIssueMutation::EditOwnComment {comment,..} => comments.as_ref().and_then(|items| items.iter().find(|item| item.handle.same_resource(comment))),
                    _ => None,
                };
                let preview = issue_writes::rebase(draft,current,comment).map_err(Failure::forge)?;
                if self.derive_forge_read_authority(owner).await? != authority { return Err(Failure::conflict("issue_draft_owner", "The selected repository or account changed.")); }
                cancelled(cancel)?;
                Ok(ForgeIssueDraftResponse::Rebased(preview))
            },
        }
    }
}
