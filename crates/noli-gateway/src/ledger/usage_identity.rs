//! Reporting identity only: never used for routing, credential access or grants.
//! Resolve the distinct accounts in a read snapshot, not the full usage history.
use std::collections::BTreeMap;

use rusqlite::{Connection, OptionalExtension, params};

use super::aggregate::{AttemptDimensions, Query};
use crate::{pricing::card::db, store::StoreError};

#[derive(Clone)]
struct Identity {
    provider: String,
    email: Option<String>,
    label: String,
}

#[derive(Clone)]
struct DisplayAccount {
    id: String,
    label: String,
}

#[derive(Default)]
pub(super) struct UsageIdentities {
    resolved: BTreeMap<String, (String, DisplayAccount)>,
    accounts: BTreeMap<String, Option<Identity>>,
    groups: BTreeMap<(String, String), Option<DisplayAccount>>,
}

impl UsageIdentities {
    fn identity(&mut self, conn: &Connection, id: &str) -> Result<Option<&Identity>, StoreError> {
        if !self.accounts.contains_key(id) {
            let identity = conn.prepare_cached(
                "SELECT i.provider,i.email,COALESCE(a.label,i.label) FROM usage_account_identity i LEFT JOIN accounts a ON a.id=i.account_id WHERE i.account_id=?1",
            ).map_err(db)?.query_row([id], |row| Ok(Identity {
                provider: row.get(0)?, email: row.get(1)?, label: row.get(2)?,
            })).optional().map_err(db)?;
            self.accounts.insert(id.to_owned(), identity);
        }
        Ok(self.accounts.get(id).and_then(Option::as_ref))
    }

    fn group(&mut self, conn: &Connection, provider: String, email: String) -> Result<Option<&DisplayAccount>, StoreError> {
        let key = (provider, email);
        if !self.groups.contains_key(&key) {
            let mut statement = conn.prepare_cached(
                "SELECT i.account_id,COALESCE(a.label,i.label),a.id IS NOT NULL FROM usage_account_identity i LEFT JOIN accounts a ON a.id=i.account_id WHERE i.provider=?1 AND i.email=?2",
            ).map_err(db)?;
            let mut rows = statement.query(params![key.0, key.1]).map_err(db)?;
            let mut selected: Option<(bool, DisplayAccount)> = None;
            while let Some(row) = rows.next().map_err(db)? {
                let account = DisplayAccount { id: row.get(0).map_err(db)?, label: row.get(1).map_err(db)? };
                let removed = !row.get::<_, bool>(2).map_err(db)?;
                // Prefer a signed-in identity for the UI's provider/account join.
                // Stable tie-break also combines duplicate live sign-ins without
                // modifying their independent credential or routing lifecycles.
                if selected.as_ref().is_none_or(|(old_removed, old)| (removed, &account.id) < (*old_removed, &old.id)) {
                    selected = Some((removed, account));
                }
            }
            self.groups.insert(key.clone(), selected.map(|(_, account)| account));
        }
        Ok(self.groups.get(&key).and_then(Option::as_ref))
    }

    pub(super) fn query(&mut self, conn: &Connection, query: &mut Query) -> Result<(), StoreError> {
        if let Some(accounts) = &mut query.accounts {
            for id in accounts.iter_mut() {
                let identity = self.identity(conn, id)?.cloned();
                if let Some(Identity { provider, email: Some(email), .. }) = identity
                    && let Some(account) = self.group(conn, provider, email)?
                {
                    id.clone_from(&account.id);
                }
            }
            accounts.sort_unstable();
            accounts.dedup();
        }
        Ok(())
    }

    pub(super) fn apply(&mut self, conn: &Connection, dimensions: &mut AttemptDimensions) -> Result<(), StoreError> {
        if dimensions.account.is_empty() { return Ok(()); }
        if let Some((provider, account)) = self.resolved.get(&dimensions.account)
            && provider == &dimensions.provider
        {
            dimensions.account.clone_from(&account.id);
            dimensions.account_label.clone_from(&account.label);
            return Ok(());
        }
        // Unknown late snapshots cannot establish an identity at read time.
        let Some(identity) = self.identity(conn, &dimensions.account)?.cloned() else {
            return Ok(());
        };
        if identity.provider != dimensions.provider { return Ok(()); }
        let original = dimensions.account.clone();
        dimensions.account_label.clone_from(&identity.label);
        if let Some(email) = identity.email
            && let Some(account) = self.group(conn, dimensions.provider.clone(), email)?
        {
            dimensions.account.clone_from(&account.id);
            dimensions.account_label.clone_from(&account.label);
        }
        self.resolved.insert(original, (dimensions.provider.clone(), DisplayAccount {
            id: dimensions.account.clone(), label: dimensions.account_label.clone(),
        }));
        Ok(())
    }
}