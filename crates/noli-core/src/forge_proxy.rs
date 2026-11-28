//! Owner-local grants. Shared approval claim calls `authorize_on` in its own transaction.
use noli_ui_api::*;
use rusqlite::{Connection, OptionalExtension, TransactionBehavior, params};
use crate::{Core, CoreError};

fn denied() -> CoreError {
    CoreError::Conflict { code: "forge_proxy_denied", message: "The forge peer grant is absent, expired, revoked or no longer matches its account and repository.".into() }
}
fn valid_id(value: &str) -> bool { !value.is_empty() && value.len() <= 256 && !value.chars().any(char::is_control) }
fn valid_peer(value: &str) -> bool { value.len() == 64 && value.bytes().all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte)) }

/// A page of grants after the cursor `?1`: a seek to the cursor (grant ids
/// are never empty), not a walk from the first grant.
pub(crate) const GRANT_PAGE: &str = "SELECT grant_json,revoked_ms FROM forge_proxy_grants WHERE grant_id>coalesce(?1,'') ORDER BY grant_id LIMIT 51";

pub fn grant_on(conn: &Connection, id: &str) -> crate::Result<Option<ForgeProxyGrantRecord>> {
    let row: Option<(String, Option<i64>)> = conn.query_row(
        "SELECT grant_json,revoked_ms FROM forge_proxy_grants WHERE grant_id=?1", [id],
        |row| Ok((row.get(0)?, row.get(1)?))).optional()?;
    row.map(|(json, revoked_ms)| Ok(ForgeProxyGrantRecord { grant: serde_json::from_str(&json)?, revoked_ms })).transpose()
}

/// Runs under the same SQLite transaction as approval consumption and the dispatch CAS.
/// The caller separately holds the live Mesh/caller fence. No network work occurs here.
pub fn authorize_on(conn: &Connection, expected: &ForgeProxyGrant, peer: &str,
    repository: &ForgeRepositoryRef, operation: &ForgeProxyOperation, now_ms: i64) -> crate::Result<()> {
    let current = grant_on(conn, &expected.grant_id)?.ok_or_else(denied)?;
    if current.revoked_ms.is_some() || current.grant != *expected || expected.scope.peer != peer
        || now_ms < expected.created_ms || now_ms >= expected.scope.expires_ms
        || repository.origin != expected.scope.origin || !expected.scope.repositories.contains(repository)
        || !expected.scope.operations.contains(operation) { return Err(denied()); }
    let account_json: Option<String> = conn.query_row("SELECT metadata FROM forge_accounts WHERE account_id=?1",
        [&expected.scope.account.0], |row| row.get(0)).optional()?;
    let account: NativeForgeAccount = serde_json::from_str(&account_json.ok_or_else(denied)?)?;
    let origin = crate::forge_identity::origin_on(conn, &expected.scope.origin)?.ok_or_else(denied)?;
    if account.origin != expected.scope.origin || account.state != ForgeAccountState::Ready
        || account.authorization_generation != expected.authorization_generation
        || origin.revision != expected.origin_revision { return Err(denied()); }
    Ok(())
}

impl Core {
    pub fn forge_proxy_issue(&self, grant: &ForgeProxyGrant) -> crate::Result<ForgeProxyGrantRecord> {
        let scope = &grant.scope;
        if !valid_id(&grant.grant_id) || !valid_id(&grant.owner_server) || !valid_peer(&grant.owner_machine)
            || !valid_peer(&scope.peer) || scope.peer == grant.owner_machine
            || scope.repositories.is_empty() || scope.repositories.len() > 64
            || scope.operations.is_empty() || scope.operations.len() > 32
            || !valid_id(&scope.account.0) || !valid_id(&scope.origin.0)
            || grant.authorization_generation == 0 || grant.origin_revision == 0
            || !valid_id(&grant.controller_generation)
            || scope.repositories.iter().any(|repository| {
                let id = repository.id.provider_id();
                id.is_empty() || id.len() > 40 || id.starts_with('0') || !id.bytes().all(|byte| byte.is_ascii_digit())
            })
            || scope.expires_ms <= grant.created_ms
            || scope.expires_ms.saturating_sub(grant.created_ms) > 30 * 24 * 60 * 60 * 1000
            || scope.repositories.iter().any(|repository| repository.origin != scope.origin)
            || scope.repositories.iter().enumerate().any(|(i, repository)| scope.repositories[..i].contains(repository))
            || scope.operations.iter().enumerate().any(|(i, operation)| scope.operations[..i].contains(operation)) {
            return Err(CoreError::InvalidInput("Specify a peer, one origin/account, distinct repositories and operations, and expiry within 30 days.".into()));
        }
        let mut conn = self.conn();
        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
        tx.execute("INSERT INTO forge_proxy_grants(grant_id,peer,account_id,expires_ms,grant_json) VALUES(?1,?2,?3,?4,?5)",
            params![grant.grant_id, scope.peer, scope.account.0, scope.expires_ms, serde_json::to_string(grant)?])?;
        for repository in &scope.repositories {
            authorize_on(&tx, grant, &scope.peer, repository, &scope.operations[0], grant.created_ms)?;
        }
        tx.commit()?;
        Ok(ForgeProxyGrantRecord { grant: grant.clone(), revoked_ms: None })
    }

    pub fn forge_proxy_grant(&self, id: &str) -> crate::Result<Option<ForgeProxyGrantRecord>> { grant_on(&*self.read()?, id) }

    pub fn forge_proxy_authorize(&self, grant: &ForgeProxyGrant, peer: &str, repository: &ForgeRepositoryRef,
        operation: &ForgeProxyOperation, now_ms: i64) -> crate::Result<()> {
        authorize_on(&*self.read()?, grant, peer, repository, operation, now_ms)
    }

    pub fn forge_proxy_revoke(&self, id: &str, now_ms: i64) -> crate::Result<ForgeProxyGrantRecord> {
        let mut conn = self.conn();
        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
        tx.execute("UPDATE forge_proxy_grants SET revoked_ms=COALESCE(revoked_ms,?2) WHERE grant_id=?1", params![id, now_ms])?;
        let record = grant_on(&tx, id)?.ok_or_else(denied)?;
        tx.commit()?;
        Ok(record)
    }

    pub fn forge_proxy_grants(&self, after: Option<&str>) -> crate::Result<(Vec<ForgeProxyGrantRecord>, Option<String>)> {
        if after.is_some_and(|id| !valid_id(id)) { return Err(denied()); }
        let conn = self.read()?;
        let mut query = conn.prepare(GRANT_PAGE)?;
        let mut grants = query.query_map([after], |row| Ok((row.get::<_, String>(0)?, row.get::<_, Option<i64>>(1)?)))?
            .map(|row| { let (json, revoked_ms) = row?; Ok(ForgeProxyGrantRecord { grant: serde_json::from_str(&json)?, revoked_ms }) })
            .collect::<crate::Result<Vec<_>>>()?;
        let next = if grants.len() > 50 { grants.pop(); grants.last().map(|record| record.grant.grant_id.clone()) } else { None };
        Ok((grants, next))
    }

    /// Called in the preparation transaction by the common approval owner.
    /// The peer is transport-derived; the remote principal is captured by that peer's server.
    pub fn forge_proxy_provenance(&self, operation: &str) -> crate::Result<Option<(String, ForgeApprovalOwner)>> {
        let row: Option<(String, String)> = self.read()?.query_row(
            "SELECT grant_id,caller_json FROM forge_proxy_operations WHERE operation_id=?1", [operation],
            |row| Ok((row.get(0)?, row.get(1)?))).optional()?;
        row.map(|(grant, caller)| Ok((grant, serde_json::from_str(&caller)?))).transpose()
    }
}

pub fn record_provenance_on(conn: &Connection, operation: &str, grant: &ForgeProxyGrant,
    caller: &ForgeApprovalOwner) -> crate::Result<()> {
    if caller.machine_id != grant.scope.peer || !valid_id(&caller.server_id)
        || caller.subject.thread_id().is_none_or(|thread| !valid_id(thread)) { return Err(denied()); }
    let encoded = serde_json::to_string(caller)?;
    conn.execute("INSERT INTO forge_proxy_operations(operation_id,grant_id,caller_json) VALUES(?1,?2,?3) ON CONFLICT(operation_id) DO NOTHING",
        params![operation, grant.grant_id, encoded])?;
    let actual: (String, String) = conn.query_row("SELECT grant_id,caller_json FROM forge_proxy_operations WHERE operation_id=?1",
        [operation], |row| Ok((row.get(0)?, row.get(1)?)))?;
    if actual.0 != grant.grant_id || actual.1 != encoded { return Err(denied()); }
    Ok(())
}

fn route_on(conn: &Connection, thread: &str) -> crate::Result<ForgeProxyRouteRecord> {
    let row: Option<(u64, Option<String>)> = conn.query_row(
        "SELECT revision,route_json FROM forge_proxy_routes WHERE thread_id=?1", [thread],
        |row| Ok((row.get(0)?, row.get(1)?))).optional()?;
    let (revision, route) = row.unwrap_or((0, None));
    Ok(ForgeProxyRouteRecord { thread_id: thread.into(), revision,
        route: route.map(|json| serde_json::from_str(&json)).transpose()? })
}

impl Core {
    /// Source-thread projection and the captured route/native owner fence commit together.
    pub fn forge_proxy_project_approval(&self, source: &ForgeApprovalOwner, route: &ForgeProxyRouteRecord,
        view: ForgeApprovalView, now_ms: i64, current: impl FnOnce() -> bool) -> crate::Result<()> {
        let thread = source.subject.thread_id().ok_or_else(denied)?;
        let expected = route.route.as_ref().ok_or_else(denied)?;
        let ForgeApprovalSubject::Remote { grant, caller, repository } = &view.operation.identity.subject else { return Err(denied()); };
        if caller.as_ref() != source || thread != route.thread_id || grant.grant_id != expected.grant_id
            || grant.owner_machine != expected.owner_machine || repository != &expected.repository
            || view.approval.binding.owner.subject != view.operation.identity.subject
            || view.approval.binding.owner.principal != source.principal
            || view.operation.identity.owner != source.principal { return Err(denied()); }
        let mut conn = self.conn();
        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
        if route_on(&tx, thread)? != *route { return Err(denied()); }
        crate::forge_approvals::owner_current(&tx, source)?;
        if !current() { return Err(denied()); }
        let mut input = crate::forge_approvals::approval_input(view, now_ms);
        // The timeline belongs to the source thread; the prompt retains the remote owner identity.
        input.subject = source.subject.clone();
        let mut out = crate::projection::Collector::default();
        crate::store::append_decided(&tx, &mut out, Some(&crate::ThreadId::new(thread)), None, now_ms,
            &crate::DecidedEvent::ForgeApprovalProjected { input })?;
        self.commit(tx, out, now_ms)?;
        Ok(())
    }
    pub fn forge_proxy_route(&self, thread: &str) -> crate::Result<ForgeProxyRouteRecord> {
        route_on(&*self.read()?, thread)
    }

    pub fn forge_proxy_set_route(&self, thread: &str, route: Option<&ForgeProxyRoute>) -> crate::Result<ForgeProxyRouteRecord> {
        if !valid_id(thread) || route.is_some_and(|route| !valid_peer(&route.owner_machine)
            || !valid_id(&route.grant_id) || !valid_id(&route.repository.origin.0)) { return Err(denied()); }
        let mut conn = self.conn();
        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let live: bool = tx.query_row("SELECT EXISTS(SELECT 1 FROM threads WHERE id=?1 AND deleted_ms IS NULL AND state!='archived')",
            [thread], |row| row.get(0))?;
        if !live { return Err(denied()); }
        let old = route_on(&tx, thread)?;
        if old.route.as_ref() == route { return Ok(old); }
        let revision = old.revision.checked_add(1).filter(|value| *value <= i64::MAX as u64).ok_or_else(denied)?;
        let json = route.map(serde_json::to_string).transpose()?;
        tx.execute("INSERT INTO forge_proxy_routes(thread_id,revision,route_json) VALUES(?1,?2,?3) ON CONFLICT(thread_id) DO UPDATE SET revision=excluded.revision,route_json=excluded.route_json",
            params![thread, revision, json])?;
        tx.commit()?;
        Ok(ForgeProxyRouteRecord { thread_id: thread.into(), revision, route: route.cloned() })
    }
}
