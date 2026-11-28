//! Disposable provider observations. This database never opens or attaches Core's database.
//! Authorization remains the account service's responsibility on both sides of every read/write.

use std::path::Path;
use parking_lot::Mutex;
use noli_ui_api::{ForgeAccountId, ForgeCacheContext, ForgeFreshness, ForgeResource,
    ForgeResourceHandle, ForgeResourceId, ForgeResourceSnapshot,
    ForgeStaleReason, ForgeValidators};
use rusqlite::{Connection, OptionalExtension, params};
use crate::{CoreError, Result};

pub const CACHE_FILE_NAME: &str = "forge-resources-cache.sqlite3";
pub const MAX_CACHE_ROWS: usize = 1024;
pub const MAX_CACHE_BYTES: usize = 32 * 1024 * 1024;
pub const MAX_RESOURCE_BYTES: usize = 1024 * 1024;
const MAX_ACTORS: i64 = 1024;

pub struct ForgeResourceCache { conn: Mutex<Connection> }

impl std::fmt::Debug for ForgeResourceCache {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ForgeResourceCache").finish_non_exhaustive()
    }
}

/// Issued only for an existing exact-context body. A concurrent 200 invalidates this ticket.
#[derive(Debug)]
pub struct ConditionalResource {
    key: String,
    account: ForgeAccountId,
    generation: u64,
    revision: String,
    validators: ForgeValidators,
}

impl ConditionalResource {
    pub fn validators(&self) -> &ForgeValidators { &self.validators }
}

fn invalid(message: &str) -> CoreError { CoreError::InvalidInput(message.to_owned()) }
fn generation_value(account: &ForgeAccountId, generation: u64) -> Result<i64> {
    if uuid::Uuid::parse_str(&account.0).is_err() || generation == 0 {
        return Err(invalid("invalid cache actor generation"));
    }
    i64::try_from(generation).map_err(|_| invalid("cache generation exceeds SQLite integer range"))
}
fn validate_handle(context: &ForgeCacheContext, handle: &ForgeResourceHandle) -> Result<()> {
    handle.validate_for(context).map_err(invalid)
}
fn validate_resource(context: &ForgeCacheContext, resource: &ForgeResource) -> Result<()> {
    resource.validate_for(context).map_err(invalid)
}
fn validate_validators(validators: &ForgeValidators) -> Result<()> {
    if [&validators.etag, &validators.last_modified].into_iter().flatten()
        .any(|v| v.is_empty() || v.len() > 2048 || v.bytes().any(|b| b < 32 || b == 127)) {
        return Err(invalid("invalid cache validator"));
    }
    Ok(())
}
fn cache_key(context: &ForgeCacheContext, handle: &ForgeResourceHandle) -> Result<String> {
    validate_handle(context, handle)?;
    // Numeric IDs define stable identity; numbers also scope the native endpoint's validators.
    let identity = match &handle.resource {
        ForgeResourceId::Github { id, number, .. } => ("github", id.as_str(), number.as_deref()),
        ForgeResourceId::Gitlab { id, number } => ("gitlab", id.as_str(), number.as_deref()),
        ForgeResourceId::GithubNode { node_id } => ("github_node", node_id.as_str(), None),
        ForgeResourceId::GitlabDiscussion { discussion_id } => ("gitlab_discussion", discussion_id.as_str(), None),
        ForgeResourceId::GitlabRelease { tag_name } => ("gitlab_release", tag_name.as_str(), None),
        ForgeResourceId::GitlabBoardItem { board_id, issue_id } => ("gitlab_board_item", board_id.as_str(), Some(issue_id.as_str())),
        ForgeResourceId::GithubTag { name } => ("github_tag", name.as_str(), None),
        ForgeResourceId::GitlabTag { name } => ("gitlab_tag", name.as_str(), None),
    };
    Ok(serde_json::to_string(&(context, handle.kind, identity))?)
}

fn collection_key(context: &ForgeCacheContext, key: &str) -> Result<String> {
    if key.len() > 16 * 1024 || key.chars().any(char::is_control)
        || !matches!(key.split_once(':'),Some(("issues"|"ci"|"reviews"|"boards"|"releases"|"metadata"|"projects"|"variables"|"repository-content"|"repository-discovery",value)) if !value.is_empty()) {
        return Err(invalid("invalid forge collection cache key"));
    }
    // Resource keys begin with a context object; this namespace cannot collide with them.
    let encoded=serde_json::to_string(&("collection", context, key))?;
    // WatchClient admits512KiB bodies. Bound metadata before its HTTP request so
    // the compact body, pagination headers and validators always fit the row cap.
    if key.starts_with("issues:watch:") && encoded.len()>64*1024 {return Err(invalid("watch collection context exceeds its cache metadata limit"));}
    Ok(encoded)
}
fn active(conn: &Connection, account: &ForgeAccountId, generation: u64) -> Result<()> {
    let generation = generation_value(account, generation)?;
    let state: Option<(i64, bool)> = conn.prepare_cached("SELECT generation,revoked FROM actors WHERE account=?1")?
        .query_row([&account.0], |r| Ok((r.get(0)?, r.get(1)?))).optional()?;
    if state != Some((generation, false)) { return Err(invalid("cache actor is revoked or not authorized for this generation")); }
    Ok(())
}

fn evict_excess(tx: &rusqlite::Transaction<'_>) -> Result<()> {
    // The trigger-maintained totals, not a scan of every resource row (whose
    // `bytes` column sits after the body's overflow pages).
    let (mut rows,mut size):(i64,i64)=tx.prepare_cached("SELECT rows,bytes FROM cache_totals WHERE id=1")?.query_row([],|r|Ok((r.get(0)?,r.get(1)?)))?;
    while rows>MAX_CACHE_ROWS as i64 || size>MAX_CACHE_BYTES as i64 {
        let (key,bytes):(String,i64)=tx.prepare_cached("SELECT cache_key,bytes FROM resources ORDER BY checked_ms,cache_key LIMIT 1")?.query_row([],|r|Ok((r.get(0)?,r.get(1)?)))?;
        tx.prepare_cached("DELETE FROM resources WHERE cache_key=?1")?.execute([key])?;
        rows-=1;size-=bytes;
    }
    Ok(())
}

impl ForgeResourceCache {
    pub fn open(data_dir: &Path) -> Result<Self> {
        // The runtime supplies its existing private directory. Do not create arbitrary directories.
        let path = data_dir.join(CACHE_FILE_NAME);
        if std::fs::symlink_metadata(&path).is_ok_and(|m| m.file_type().is_symlink()) {
            return Err(invalid("forge cache cannot be a symbolic link"));
        }
        let conn = Connection::open(&path)?;
        conn.busy_timeout(std::time::Duration::from_secs(5))?;
        #[cfg(test)]
        conn.commit_hook(Some(|| { tests::OPEN_COMMITS.with(|count| count.set(count.get() + 1)); false }))?;
        let version: u32 = conn.pragma_query_value(None, "user_version", |r| r.get(0))?;
        let application: u32 = conn.pragma_query_value(None, "application_id", |r| r.get(0))?;
        const APPLICATION: u32 = 0x4e464352;
        let fresh = version == 0 && application == 0;
        if fresh {
            let tables: u32 = conn.prepare_cached("SELECT count(*) FROM sqlite_schema WHERE type='table'")?.query_row([], |r| r.get(0))?;
            if tables != 0 { return Err(invalid("refusing to modify a non-cache database")); }
            // Settings for the not-yet-written file; the header is written below.
            conn.execute_batch("PRAGMA page_size=4096; PRAGMA auto_vacuum=FULL;")?;
        } else if application != APPLICATION || version != 1 {
            return Err(invalid("unknown forge cache application or schema version"));
        }
        let page_size: u32 = conn.pragma_query_value(None, "page_size", |r| r.get(0))?;
        if page_size != 4096 { return Err(invalid("unsupported forge cache page size")); }
        // Journal mode can't change inside a transaction. Everything after it is
        // one transaction: each autocommit statement under `journal_mode=DELETE`
        // is its own journal create, fsync and delete, which made a fresh open
        // take tens of seconds on a disk busy with other writers (#274).
        conn.execute_batch("PRAGMA journal_mode=DELETE; PRAGMA secure_delete=ON;
            PRAGMA auto_vacuum=FULL; PRAGMA max_page_count=16384;")?;
        let tx = conn.unchecked_transaction()?;
        if fresh {
            tx.execute_batch("PRAGMA application_id=1313227602; PRAGMA user_version=1;")?;
            tx.execute_batch("CREATE TABLE actors(account TEXT PRIMARY KEY,generation INTEGER NOT NULL,revoked INTEGER NOT NULL CHECK(revoked IN(0,1)));
                CREATE TABLE resources(cache_key TEXT PRIMARY KEY,account TEXT NOT NULL,
                    body TEXT NOT NULL,fetched_ms INTEGER NOT NULL,checked_ms INTEGER NOT NULL,
                    validators TEXT NOT NULL,revision TEXT NOT NULL,bytes INTEGER NOT NULL);
                CREATE INDEX resources_account ON resources(account);
                CREATE INDEX resources_age ON resources(checked_ms,cache_key);")?;
            // Totals are maintained by triggers in the writing transaction.
            tx.execute_batch("CREATE TABLE cache_totals(id INTEGER PRIMARY KEY CHECK(id=1),rows INTEGER NOT NULL,bytes INTEGER NOT NULL);
                INSERT INTO cache_totals(id,rows,bytes) VALUES(1,0,0);
                CREATE TRIGGER cache_totals_insert AFTER INSERT ON resources
                BEGIN UPDATE cache_totals SET rows=rows+1,bytes=bytes+NEW.bytes WHERE id=1; END;
                CREATE TRIGGER cache_totals_update AFTER UPDATE OF bytes ON resources
                BEGIN UPDATE cache_totals SET bytes=bytes-OLD.bytes+NEW.bytes WHERE id=1; END;
                CREATE TRIGGER cache_totals_delete AFTER DELETE ON resources
                BEGIN UPDATE cache_totals SET rows=rows-1,bytes=bytes-OLD.bytes WHERE id=1; END;")?;
        }
        tx.commit()?;
        noli_platform::fs::set_private(&path)
            .map_err(|_| invalid("could not restrict forge cache permissions"))?;
        #[cfg(test)]
        conn.commit_hook(None::<fn() -> bool>)?;
        Ok(Self { conn: Mutex::new(conn) })
    }

    /// Called only after the real account service has validated the current actor.
    pub fn reauthorize(&self, account: &ForgeAccountId, generation: u64) -> Result<()> {
        let generation = generation_value(account, generation)?;
        let mut conn = self.conn.lock();
        let tx = conn.transaction()?;
        let previous: Option<(i64, bool)> = tx.prepare_cached("SELECT generation,revoked FROM actors WHERE account=?1")?
            .query_row([&account.0], |r| Ok((r.get(0)?, r.get(1)?))).optional()?;
        if previous.is_some_and(|(g, _)| g <= 0) { return Err(CoreError::Corrupt("invalid stored cache generation".into())); }
        if previous.is_some_and(|(g, revoked)| generation < g || (generation == g && revoked)) {
            return Err(invalid("revoked cache generation cannot be reauthorized"));
        }
        if previous == Some((generation, false)) { return Ok(()); }
        if previous.is_none() && tx.prepare_cached("SELECT count(*) FROM actors")?.query_row([], |r| r.get::<_, i64>(0))? >= MAX_ACTORS {
            return Err(invalid("forge cache actor limit reached"));
        }
        tx.prepare_cached("DELETE FROM resources WHERE account=?1")?.execute([&account.0])?;
        tx.prepare_cached("INSERT INTO actors(account,generation,revoked) VALUES(?1,?2,0)
            ON CONFLICT(account) DO UPDATE SET generation=excluded.generation,revoked=0")?.execute(params![account.0, generation])?;
        tx.commit()?;
        Ok(())
    }

    pub fn purge_account(&self, account: &ForgeAccountId) -> Result<usize> {
        let mut conn = self.conn.lock();
        let tx = conn.transaction()?;
        let removed = tx.prepare_cached("DELETE FROM resources WHERE account=?1")?.execute([&account.0])?;
        tx.prepare_cached("UPDATE actors SET revoked=1 WHERE account=?1")?.execute([&account.0])?;
        tx.commit()?;
        Ok(removed)
    }

    /// Cleanup after a revoked in-flight authorization must not erase a newer reconnect.
    pub fn purge_account_generation(&self, account: &ForgeAccountId, generation: u64) -> Result<usize> {
        let generation = generation_value(account, generation)?;
        let mut conn = self.conn.lock();
        let tx = conn.transaction()?;
        let current: Option<i64> = tx.prepare_cached("SELECT generation FROM actors WHERE account=?1")?
            .query_row([&account.0], |r| r.get(0)).optional()?;
        if current.is_some_and(|g| g > generation) { return Ok(0); }
        if current.is_some_and(|g| g <= 0) { return Err(CoreError::Corrupt("invalid stored cache generation".into())); }
        if current.is_none() && tx.prepare_cached("SELECT count(*) FROM actors")?.query_row([], |r| r.get::<_, i64>(0))? >= MAX_ACTORS {
            return Err(invalid("forge cache actor limit reached"));
        }
        let removed = tx.prepare_cached("DELETE FROM resources WHERE account=?1")?.execute([&account.0])?;
        tx.prepare_cached("INSERT INTO actors(account,generation,revoked) VALUES(?1,?2,1)
            ON CONFLICT(account) DO UPDATE SET generation=excluded.generation,revoked=1")?
            .execute(params![account.0, generation])?;
        tx.commit()?;
        Ok(removed)
    }
    /// Cache reads are always stale until an exact-context network response confirms them.
    pub fn read(&self, context: &ForgeCacheContext, handle: &ForgeResourceHandle, offline: bool) -> Result<Option<ForgeResourceSnapshot>> {
        let key = cache_key(context, handle)?;
        let conn = self.conn.lock();
        active(&conn, &context.account, context.authorization_generation)?;
        let row: Option<(String, i64, i64, String)> = conn.prepare_cached(
            "SELECT body,fetched_ms,checked_ms,validators FROM resources WHERE cache_key=?1 AND account=?2")?
            .query_row(params![key, context.account.0], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?))).optional()?;
        drop(conn);
        let snapshot=row.map(|(body, fetched_ms, checked_ms, validators)| {
            let resource = serde_json::from_str(&body)?;
            validate_resource(context, &resource)?;
            if !resource.handle.same_resource(handle) { return Err(invalid("cached resource identity contradicts requested handle")); }
            let validators = serde_json::from_str(&validators)?;
            validate_validators(&validators)?;
            Ok::<_,CoreError>(ForgeResourceSnapshot { resource, fetched_ms, validators,
                freshness: ForgeFreshness::Stale { checked_ms, reason: if offline { ForgeStaleReason::Offline } else { ForgeStaleReason::NotRevalidated } } })
        }).transpose()?;
        active(&self.conn.lock(), &context.account, context.authorization_generation)?;
        Ok(snapshot)
    }

    pub fn conditional(&self, context: &ForgeCacheContext, handle: &ForgeResourceHandle) -> Result<Option<ConditionalResource>> {
        let key = cache_key(context, handle)?;
        let conn = self.conn.lock();
        active(&conn, &context.account, context.authorization_generation)?;
        let row: Option<(String, String)> = conn.prepare_cached("SELECT revision,validators FROM resources WHERE cache_key=?1 AND account=?2")?
            .query_row(params![key, context.account.0], |r| Ok((r.get(0)?, r.get(1)?))).optional()?;
        row.map(|(revision, value)| {
            let validators: ForgeValidators = serde_json::from_str(&value)?;
            validate_validators(&validators)?;
            Ok(ConditionalResource { key, revision, validators, account: context.account.clone(), generation: context.authorization_generation })
        }).transpose().map(|v| v.filter(|v| v.validators.etag.is_some() || v.validators.last_modified.is_some()))
    }

    pub fn store_200(&self, context: &ForgeCacheContext, resource: ForgeResource, fetched_ms: i64, validators: ForgeValidators) -> Result<ForgeResourceSnapshot> {
        validate_resource(context, &resource)?;
        validate_validators(&validators)?;
        if fetched_ms < 0 { return Err(invalid("negative cache timestamp")); }
        let key = cache_key(context, &resource.handle)?;
        let body = serde_json::to_string(&resource)?;
        let encoded_validators = serde_json::to_string(&validators)?;
        let bytes = body.len() + key.len() + encoded_validators.len();
        if bytes > MAX_RESOURCE_BYTES { return Err(invalid("resource exceeds cache row byte limit")); }
        let mut conn = self.conn.lock();
        active(&conn, &context.account, context.authorization_generation)?;
        let tx = conn.transaction()?;
        tx.prepare_cached("INSERT INTO resources(cache_key,account,body,fetched_ms,checked_ms,validators,revision,bytes)
            VALUES(?1,?2,?3,?4,?4,?5,?6,?7) ON CONFLICT(cache_key) DO UPDATE SET
            body=excluded.body,fetched_ms=excluded.fetched_ms,checked_ms=excluded.checked_ms,
            validators=excluded.validators,revision=excluded.revision,bytes=excluded.bytes")?
            .execute(params![key, context.account.0, body, fetched_ms, encoded_validators, uuid::Uuid::new_v4().to_string(), bytes as i64])?;
        evict_excess(&tx)?;
        tx.commit()?;
        Ok(ForgeResourceSnapshot { resource, fetched_ms, validators, freshness: ForgeFreshness::Fresh { checked_ms: fetched_ms } })
    }

    /// Restored collection data is stale. The consumer validates every typed handle before use.
    pub fn read_collection<T: serde::de::DeserializeOwned>(&self, context: &ForgeCacheContext, key: &str, offline: bool) -> Result<Option<noli_ui_api::ForgeCollectionSnapshot<T>>> {
        let key = collection_key(context, key)?;
        let conn = self.conn.lock();
        active(&conn, &context.account, context.authorization_generation)?;
        let row: Option<(String, i64, i64, String)> = conn.prepare_cached(
            "SELECT body,fetched_ms,checked_ms,validators FROM resources WHERE cache_key=?1 AND account=?2")?
            .query_row(params![key, context.account.0], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?))).optional()?;
        drop(conn);
        let snapshot=row.map(|(body, fetched_ms, checked_ms, validators)| {
            let validators = serde_json::from_str(&validators)?;
            validate_validators(&validators)?;
            Ok::<_,CoreError>(noli_ui_api::ForgeCollectionSnapshot { data: serde_json::from_str(&body)?, fetched_ms, validators,
                freshness: ForgeFreshness::Stale { checked_ms, reason: if offline { ForgeStaleReason::Offline } else { ForgeStaleReason::NotRevalidated } } })
        }).transpose()?;
        active(&self.conn.lock(), &context.account, context.authorization_generation)?;
        Ok(snapshot)
    }

    pub fn conditional_collection(&self, context:&ForgeCacheContext, key:&str)->Result<Option<ConditionalResource>> {
        let key=collection_key(context,key)?;
        let conn=self.conn.lock();active(&conn,&context.account,context.authorization_generation)?;
        let row:Option<(String,String)>=conn.prepare_cached("SELECT revision,validators FROM resources WHERE cache_key=?1 AND account=?2")?.query_row(params![key,context.account.0],|r|Ok((r.get(0)?,r.get(1)?))).optional()?;
        drop(conn);
        row.map(|(revision,value)| {
            let validators:ForgeValidators=serde_json::from_str(&value)?;validate_validators(&validators)?;
            Ok(ConditionalResource {key,revision,validators,account:context.account.clone(),generation:context.authorization_generation})
        }).transpose().map(|ticket|ticket.filter(|ticket|ticket.validators.etag.is_some()||ticket.validators.last_modified.is_some()))
    }

    pub fn confirm_collection_304<T:serde::de::DeserializeOwned>(&self,context:&ForgeCacheContext,key:&str,ticket:ConditionalResource,checked_ms:i64)->Result<noli_ui_api::ForgeCollectionSnapshot<T>> {
        let key=collection_key(context,key)?;
        if key!=ticket.key || context.account!=ticket.account || context.authorization_generation!=ticket.generation || checked_ms<0 {return Err(invalid("304 collection context changed"));}
        let mut conn=self.conn.lock();active(&conn,&context.account,context.authorization_generation)?;let tx=conn.transaction()?;
        let row:Option<(String,i64,String,i64)>=tx.prepare_cached("SELECT body,fetched_ms,validators,checked_ms FROM resources WHERE cache_key=?1 AND account=?2 AND revision=?3")?.query_row(params![key,context.account.0,ticket.revision],|r|Ok((r.get(0)?,r.get(1)?,r.get(2)?,r.get(3)?))).optional()?;
        let (body,fetched_ms,validators,previous)=row.ok_or_else(||invalid("304 collection body was purged or replaced"))?;
        if checked_ms<previous {return Err(invalid("304 collection timestamp predates its observation"));}
        let data=serde_json::from_str(&body)?;let validators=serde_json::from_str(&validators)?;validate_validators(&validators)?;
        tx.prepare_cached("UPDATE resources SET checked_ms=?1 WHERE cache_key=?2")?.execute(params![checked_ms,key])?;tx.commit()?;
        Ok(noli_ui_api::ForgeCollectionSnapshot {data,fetched_ms,validators,freshness:ForgeFreshness::Fresh {checked_ms}})
    }

    /// Collections share the resource table, actor revocation, row and byte limits.
    pub fn store_collection<T: serde::Serialize>(&self, context: &ForgeCacheContext, key: &str, data: T, fetched_ms: i64, validators: ForgeValidators) -> Result<noli_ui_api::ForgeCollectionSnapshot<T>> {
        self.store_collection_observation(context, key, data, fetched_ms, validators, false)
    }

    /// An identical observation is fresh in this response but does not rewrite its durable row.
    pub fn store_collection_if_changed<T: serde::Serialize>(&self, context: &ForgeCacheContext, key: &str, data: T, fetched_ms: i64, validators: ForgeValidators) -> Result<noli_ui_api::ForgeCollectionSnapshot<T>> {
        self.store_collection_observation(context, key, data, fetched_ms, validators, true)
    }

    fn store_collection_observation<T: serde::Serialize>(&self, context: &ForgeCacheContext, key: &str, data: T, fetched_ms: i64, validators: ForgeValidators, skip_unchanged: bool) -> Result<noli_ui_api::ForgeCollectionSnapshot<T>> {
        let key = collection_key(context, key)?;
        validate_validators(&validators)?;
        if fetched_ms < 0 { return Err(invalid("negative cache timestamp")); }
        let body = serde_json::to_string(&data)?;
        let encoded_validators = serde_json::to_string(&validators)?;
        let bytes = body.len() + key.len() + encoded_validators.len();
        if bytes > MAX_RESOURCE_BYTES { return Err(invalid("collection exceeds cache row byte limit")); }
        let mut conn = self.conn.lock();
        active(&conn, &context.account, context.authorization_generation)?;
        if skip_unchanged && conn.prepare_cached("SELECT 1 FROM resources WHERE cache_key=?1 AND account=?2 AND body=?3 AND validators=?4")?
            .query_row(params![key, context.account.0, body, encoded_validators], |_| Ok(())).optional()?.is_some() {
            return Ok(noli_ui_api::ForgeCollectionSnapshot { data, fetched_ms, validators, freshness: ForgeFreshness::Fresh { checked_ms: fetched_ms } });
        }
        let tx = conn.transaction()?;
        tx.prepare_cached("INSERT INTO resources(cache_key,account,body,fetched_ms,checked_ms,validators,revision,bytes)
            VALUES(?1,?2,?3,?4,?4,?5,?6,?7) ON CONFLICT(cache_key) DO UPDATE SET
            body=excluded.body,fetched_ms=excluded.fetched_ms,checked_ms=excluded.checked_ms,
            validators=excluded.validators,revision=excluded.revision,bytes=excluded.bytes")?
            .execute(params![key, context.account.0, body, fetched_ms, encoded_validators, uuid::Uuid::new_v4().to_string(), bytes as i64])?;
        evict_excess(&tx)?;
        tx.commit()?;
        Ok(noli_ui_api::ForgeCollectionSnapshot { data, fetched_ms, validators, freshness: ForgeFreshness::Fresh { checked_ms: fetched_ms } })
    }

    /// A 304 without a matching issued conditional ticket cannot refresh anything.
    pub fn confirm_304(&self, context: &ForgeCacheContext, handle: &ForgeResourceHandle, ticket: ConditionalResource, checked_ms: i64) -> Result<ForgeResourceSnapshot> {
        let key = cache_key(context, handle)?;
        if key != ticket.key || context.account != ticket.account || context.authorization_generation != ticket.generation || checked_ms < 0 {
            return Err(invalid("304 does not match its conditional request context"));
        }
        let mut conn = self.conn.lock();
        active(&conn, &context.account, context.authorization_generation)?;
        let tx = conn.transaction()?;
        let row: Option<(String, i64, String, i64)> = tx.prepare_cached("SELECT body,fetched_ms,validators,checked_ms FROM resources WHERE cache_key=?1 AND account=?2 AND revision=?3")?
            .query_row(params![key, context.account.0, ticket.revision], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?))).optional()?;
        let (body, fetched_ms, validators, previous_check) = row.ok_or_else(|| invalid("304 body was purged or replaced"))?;
        if checked_ms < previous_check { return Err(invalid("304 timestamp predates cached observation")); }
        let resource = serde_json::from_str(&body)?;
        validate_resource(context, &resource)?;
        if !resource.handle.same_resource(handle) { return Err(invalid("304 resource identity contradicts requested handle")); }
        let validators = serde_json::from_str(&validators)?;
        validate_validators(&validators)?;
        // Only a new 200 changes the body incarnation and invalidates other tickets.
        tx.prepare_cached("UPDATE resources SET checked_ms=?1 WHERE cache_key=?2")?
            .execute(params![checked_ms, key])?;
        tx.commit()?;
        Ok(ForgeResourceSnapshot { resource, fetched_ms, validators, freshness: ForgeFreshness::Fresh { checked_ms } })
    }
}

#[cfg(test)]
mod tests {
    thread_local! { pub(super) static OPEN_COMMITS: std::cell::Cell<u32> = const { std::cell::Cell::new(0) }; }

    /// #274: each autocommit statement is a separately journaled and fsynced
    /// commit, so opening must create its header and schema in one transaction,
    /// and reopening an existing cache must not rewrite its schema.
    #[test]
    fn open_creates_the_schema_in_one_transaction() {
        let dir = tempfile::tempdir().unwrap();
        OPEN_COMMITS.with(|count| count.set(0));
        drop(super::ForgeResourceCache::open(dir.path()).unwrap());
        // Each settings pragma batch commits once on a new file; the header and
        // schema are one more. One commit per statement, as before, was nine.
        assert!(OPEN_COMMITS.with(std::cell::Cell::get) <= 3, "fresh open committed {} times", OPEN_COMMITS.with(std::cell::Cell::get));
        OPEN_COMMITS.with(|count| count.set(0));
        drop(super::ForgeResourceCache::open(dir.path()).unwrap());
        // Only the connection settings batch; the schema transaction writes nothing.
        assert!(OPEN_COMMITS.with(std::cell::Cell::get) <= 1, "reopen committed {} times", OPEN_COMMITS.with(std::cell::Cell::get));
    }

    use super::*;
    use noli_ui_api::{ForgeRepositoryRef, ForgeOriginId, StableRepositoryId};

    #[test]
    #[allow(clippy::unwrap_used)]
    fn identical_management_observations_do_not_change_the_database() {
        let dir = tempfile::tempdir().unwrap();
        let cache = ForgeResourceCache::open(dir.path()).unwrap();
        let context = ForgeCacheContext {
            repository: ForgeRepositoryRef {origin: ForgeOriginId("https://git.example".into()), id: StableRepositoryId::Gitlab {project_id:"17".into()}},
            account: ForgeAccountId("019a12a0-0000-7000-8000-000000000001".into()), authorization_generation:1,
            binding_generation:Some(1), origin_revision:1, ca_policy:None,
        };
        cache.reauthorize(&context.account,1).unwrap();
        for key in ["metadata:labels", "projects:boards", "boards:discover"] {
            let data = serde_json::json!({"items":[]});
            cache.store_collection_if_changed(&context,key,&data,100,ForgeValidators::default()).unwrap();
            let changes = cache.conn.lock().total_changes();
            for now in [200,300,400] {
                let fresh = cache.store_collection_if_changed(&context,key,&data,now,ForgeValidators::default()).unwrap();
                assert_eq!(fresh.freshness,ForgeFreshness::Fresh {checked_ms:now});
                assert_eq!(cache.conn.lock().total_changes(),changes);
                let stored = cache.read_collection::<serde_json::Value>(&context,key,true).unwrap().unwrap();
                assert_eq!(stored.fetched_ms,100);
                assert_eq!(stored.freshness,ForgeFreshness::Stale {checked_ms:100,reason:ForgeStaleReason::Offline});
            }
            cache.store_collection_if_changed(&context,key,serde_json::json!({"items":[1]}),500,ForgeValidators::default()).unwrap();
            assert!(cache.conn.lock().total_changes() > changes);
        }
    }
}
