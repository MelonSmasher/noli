//! Explicit saves only. No startup worker or network dispatch reads this table.
use noli_ui_api::{ForgeCacheContext, ForgeReadOwner, ForgeIssueDraft, ForgeIssueDraftContent, ForgeIssueDraftPage};
use rusqlite::{params, OptionalExtension, TransactionBehavior};
use crate::{Core, CoreError};

type Result<T, E = CoreError> = std::result::Result<T, E>;
fn scope(owner: &ForgeReadOwner, context: &ForgeCacheContext) -> Result<String> {
    // Authorization generations may change while offline. Every access reauthorizes this
    // stable owner/account/repository partition; a draft never carries a send grant.
    Ok(serde_json::to_string(&(owner, &context.repository, &context.account))?)
}
fn revision(value: u64) -> Result<i64> {
    i64::try_from(value).map_err(|_| CoreError::InvalidInput("Draft revision is outside its durable range.".into()))
}
impl Core {
    pub fn forge_issue_draft(&self, owner: &ForgeReadOwner, context: &ForgeCacheContext, id: &str) -> Result<Option<ForgeIssueDraft>> {
        let value: Option<String> = self.read()?.prepare_cached("SELECT draft_json FROM forge_issue_drafts WHERE scope_key=?1 AND id=?2")?
            .query_row(params![scope(owner, context)?, id], |row| row.get(0)).optional()?;
        value.map(|value| serde_json::from_str(&value).map_err(CoreError::from)).transpose()
    }
    pub fn save_forge_issue_draft(&self, owner: &ForgeReadOwner, context: &ForgeCacheContext, id: &str,
        expected_revision: Option<u64>, content: ForgeIssueDraftContent, now_ms: i64) -> Result<ForgeIssueDraft> {
        content.validate(context).map_err(|error| CoreError::InvalidInput(error.into()))?;
        if uuid::Uuid::parse_str(id).is_err() { return Err(CoreError::InvalidInput("Draft needs a UUID.".into())); }
        let scope_key = scope(owner, context)?;
        let mut conn = self.conn();
        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let prior: Option<(i64, i64)> = tx.prepare_cached("SELECT revision,created_ms FROM forge_issue_drafts WHERE scope_key=?1 AND id=?2")?
            .query_row(params![scope_key, id], |row| Ok((row.get(0)?,row.get(1)?))).optional()?;
        if prior.as_ref().map(|value| value.0) != expected_revision.map(revision).transpose()? {
            return Err(CoreError::conflict("issue_draft_changed", "Draft changed in another window. Reload it before saving."));
        }
        let next_revision = match prior { Some((value, _)) => value.checked_add(1).ok_or_else(|| CoreError::InvalidInput("Draft revision exhausted.".into()))?, None => 0 };
        let draft = ForgeIssueDraft { id:id.into(), owner:owner.clone(), context:context.clone(), revision:next_revision as u64,
            content, created_ms:prior.map_or(now_ms, |value| value.1), updated_ms:now_ms };
        let encoded = serde_json::to_string(&draft)?;
        if encoded.len() > 512 * 1024 { return Err(CoreError::InvalidInput("Draft exceeds 512 KiB.".into())); }
        if prior.is_some() {
            tx.execute("UPDATE forge_issue_drafts SET revision=?1,draft_json=?2,updated_ms=?3 WHERE scope_key=?4 AND id=?5",params![next_revision,encoded,now_ms,scope_key,id])?;
        } else {
            let count: i64 = tx.query_row("SELECT count(*) FROM forge_issue_drafts WHERE scope_key=?1",[&scope_key],|row| row.get(0))?;
            if count >= 100 { return Err(CoreError::InvalidInput("This account and repository already has 100 saved drafts. Delete a draft before saving another.".into())); }
            tx.execute("INSERT INTO forge_issue_drafts(id,scope_key,revision,draft_json,created_ms,updated_ms) VALUES (?1,?2,0,?3,?4,?4)",params![id,scope_key,encoded,now_ms])?;
        }
        tx.commit()?;
        Ok(draft)
    }
    pub fn delete_forge_issue_draft(&self, owner: &ForgeReadOwner, context: &ForgeCacheContext, id: &str, expected_revision: u64) -> Result<()> {
        let changed = self.conn().execute("DELETE FROM forge_issue_drafts WHERE scope_key=?1 AND id=?2 AND revision=?3",params![scope(owner,context)?,id,revision(expected_revision)?])?;
        if changed != 1 { return Err(CoreError::conflict("issue_draft_changed", "Draft was changed or deleted. Reload the draft list.")); }
        Ok(())
    }
    pub fn list_forge_issue_drafts(&self, owner: &ForgeReadOwner, context: &ForgeCacheContext, after: Option<&str>) -> Result<ForgeIssueDraftPage> {
        let conn = self.read()?;
        let mut query = conn.prepare_cached("SELECT draft_json FROM forge_issue_drafts WHERE scope_key=?1 AND id>?2 ORDER BY id LIMIT 9")?;
        let mut rows = query.query(params![scope(owner,context)?,after.unwrap_or("")])?;
        let mut drafts = Vec::with_capacity(8);
        let mut next = None;
        while let Some(row) = rows.next()? {
            if drafts.len() == 8 { next = drafts.last().map(|draft: &ForgeIssueDraft| draft.id.clone()); break; }
            let value: String = row.get(0)?;
            drafts.push(serde_json::from_str(&value)?);
        }
        Ok(ForgeIssueDraftPage { drafts, next })
    }
}
