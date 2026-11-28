//! Durable forge configuration and stable associations, not disposable API cache.
//!
//! These tables are independent of the decided-event projections. Rebuilding
//! projects cannot erase them and does not rewrite historical repository JSON.

use noli_ui_api::{
    ForgeCaPolicyRef, ForgeKind, ForgeOrigin, ForgeOriginId, ForgeOriginProbe,
    ForgeRepository, ForgeRepositoryRef, RepositoryIdentity, StableRepositoryId,
};
use rusqlite::{Connection, OptionalExtension, TransactionBehavior, params};
use serde::{Deserialize, Serialize};

use crate::{Core, CoreError, ProjectId};
use crate::projection::Collector;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ForgeRemoteDirection { Fetch, Push }

impl ForgeRemoteDirection {
    fn as_str(self) -> &'static str {
        match self { Self::Fetch => "fetch", Self::Push => "push" }
    }
}

/// Locator keys contain a credential-free, resolved transport host/path only.
/// Multiple push destinations remain separate rows rather than overwriting fetch.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ForgeRemoteBinding {
    pub project_id: ProjectId,
    pub remote: String,
    pub direction: ForgeRemoteDirection,
    pub locator_key: String,
    pub origin: ForgeOriginId,
    pub stable: Option<StableRepositoryId>,
}

fn invalid(message: &str) -> CoreError { CoreError::InvalidInput(message.into()) }

pub(crate) fn origin_on(conn: &Connection, origin: &ForgeOriginId) -> Result<Option<ForgeOrigin>, CoreError> {
    let value: Option<String> = conn.prepare_cached("SELECT configuration FROM forge_origins WHERE origin_id = ?1")?
        .query_row([&origin.0], |row| row.get(0)).optional()?;
    value.map(|value| serde_json::from_str(&value).map_err(CoreError::from)).transpose()
}

fn repository_on(conn: &Connection, origin: &ForgeOriginId, provider_id: &str) -> Result<Option<ForgeRepository>, CoreError> {
    let value: Option<(String, i64)> = conn.prepare_cached("SELECT observation, fetched_ms FROM forge_repositories WHERE origin_id = ?1 AND provider_id = ?2")?
        .query_row(params![origin.0, provider_id], |row| Ok((row.get(0)?, row.get(1)?))).optional()?;
    value.map(|(value, fetched_ms)| {
        let mut repository: ForgeRepository = serde_json::from_str(&value)?;
        repository.fetched_ms = fetched_ms;
        Ok(repository)
    }).transpose()
}

fn remote_binding_on(conn: &Connection, project: &str, remote: &str, direction: ForgeRemoteDirection, locator_key: &str) -> Result<Option<(ForgeOriginId, Option<String>, ForgeKind)>, CoreError> {
    let row: Option<(String, Option<String>, ForgeKind)> = conn.prepare_cached(
        "SELECT b.origin_id, b.provider_id, o.provider FROM project_forge_bindings b JOIN forge_origins o ON o.origin_id = b.origin_id
         WHERE b.project_id = ?1 AND b.remote = ?2 AND b.direction = ?3 AND b.locator_key = ?4"
    )?.query_row(params![project, remote, direction.as_str(), locator_key], |row| {
        let provider = match row.get_ref(2)? {
            rusqlite::types::ValueRef::Text(value) if value == b"github" => ForgeKind::Github,
            rusqlite::types::ValueRef::Text(value) if value == b"gitlab" => ForgeKind::Gitlab,
            _ => return Err(rusqlite::Error::InvalidQuery),
        };
        Ok((row.get(0)?, row.get(1)?, provider))
    }).optional()?;
    Ok(row.map(|(origin, provider_id, provider)| (ForgeOriginId(origin), provider_id, provider)))
}

pub(crate) fn enrich_forge_identity_on(conn: &Connection, project: &str, identity: &mut RepositoryIdentity) -> Result<(), CoreError> {
    let Some((origin, provider_id, provider)) = remote_binding_on(conn, project, &identity.remote, ForgeRemoteDirection::Fetch, &identity.key)? else { return Ok(()); };
    if identity.forge != Some(provider) || identity.origin.as_ref().is_some_and(|id| *id != origin) {
        return Ok(());
    }
    let repository = provider_id.map(|id| repository_on(conn, &origin, &id)?.ok_or_else(|| invalid("Stable repository association is missing."))).transpose()?;
    identity.origin = Some(origin);
    identity.stable = None;
    if let Some(repository) = repository {
        identity.stable = Some(repository.repository.id);
        identity.path = repository.path;
        identity.web_url = Some(repository.web_url);
    }
    Ok(())
}

fn touch_repository_projects(conn: &Connection, reference: &ForgeRepositoryRef, out: &mut Collector) -> Result<(), CoreError> {
    let mut statement = conn.prepare_cached(
        "SELECT DISTINCT b.project_id FROM project_forge_bindings b JOIN projects p ON p.id = b.project_id
         WHERE b.origin_id = ?1 AND b.provider_id = ?2"
    )?;
    for project in statement.query_map(params![reference.origin.0, reference.id.provider_id()], |row| row.get::<_, String>(0))? {
        out.touch_project(&ProjectId::new(project?));
    }
    Ok(())
}

fn put_repository_on(conn: &Connection, repository: &ForgeRepository) -> Result<bool, CoreError> {
    let reference = &repository.repository;
    let origin = origin_on(conn, &reference.origin)?.ok_or_else(|| invalid("Forge origin is not registered."))?;
    if reference.id.provider() != origin.provider || reference.id.provider_id().is_empty() {
        return Err(invalid("Stable repository identity does not match its registered provider."));
    }
    if let Some(upstream) = &repository.upstream {
        if upstream == reference { return Err(invalid("Repository cannot be its own upstream.")); }
        let Some(parent) = repository_on(conn, &upstream.origin, upstream.id.provider_id())? else {
            return Err(invalid("Upstream repository must be stored before the fork."));
        };
        if parent.repository != *upstream { return Err(invalid("Upstream stable identity does not match.")); }
    }
    let previous = repository_on(conn, &reference.origin, reference.id.provider_id())?;
    if previous.as_ref().is_some_and(|old| old.repository != *reference) {
        return Err(invalid("Provider numeric ID changed its stable node identity."));
    }
    if previous.as_ref().is_some_and(|old| old.fetched_ms > repository.fetched_ms) {
        return Ok(false);
    }
    let changed = previous.as_ref() != Some(repository);
    if changed {
        conn.execute(
            "INSERT INTO forge_repositories (origin_id, provider_id, path, fetched_ms, observation)
             VALUES (?1, ?2, ?3, ?4, ?5) ON CONFLICT (origin_id, provider_id) DO UPDATE SET
             path = excluded.path, fetched_ms = excluded.fetched_ms, observation = excluded.observation",
            params![reference.origin.0, reference.id.provider_id(), repository.path, repository.fetched_ms,
                serde_json::to_string(repository)?],
        )?;
    } else {
        conn.execute(
            "UPDATE forge_repositories SET fetched_ms = ?3 WHERE origin_id = ?1 AND provider_id = ?2 AND fetched_ms < ?3",
            params![reference.origin.0, reference.id.provider_id(), repository.fetched_ms],
        )?;
    }
    Ok(changed)
}

impl Core {
    /// Caller validates certificate material with the native transport before storing.
    /// Public CA certificates are not account credentials. References are immutable.
    pub fn put_forge_ca_policy(&self, policy: &ForgeCaPolicyRef, pem: &[u8]) -> Result<bool, CoreError> {
        let Some(digest) = policy.0.strip_prefix("sha256:") else { return Err(invalid("Invalid CA policy reference.")); };
        if digest.len() != 64 || !digest.bytes().all(|c| c.is_ascii_hexdigit() && !c.is_ascii_uppercase())
            || pem.is_empty() || pem.len() > 1024 * 1024
        { return Err(invalid("Invalid CA policy material or content-addressed reference.")); }
        let mut conn = self.conn();
        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let stored: Option<Vec<u8>> = tx.query_row(
            "SELECT pem FROM forge_ca_policies WHERE policy_ref = ?1", [&policy.0], |row| row.get(0),
        ).optional()?;
        if let Some(stored) = stored {
            if stored != pem { return Err(invalid("CA policy reference already has different immutable material.")); }
            return Ok(false);
        }
        tx.execute("INSERT INTO forge_ca_policies (policy_ref, pem) VALUES (?1, ?2)", params![policy.0, pem])?;
        tx.commit()?;
        Ok(true)
    }

    pub fn forge_ca_policy(&self, policy: &ForgeCaPolicyRef) -> Result<Option<Vec<u8>>, CoreError> {
        Ok(self.read()?.query_row("SELECT pem FROM forge_ca_policies WHERE policy_ref = ?1", [&policy.0], |row| row.get(0)).optional()?)
    }

    /// Explicit configuration change with a monotonic revision, never a probe side effect.
    pub fn put_forge_origin(&self, origin: &ForgeOrigin) -> Result<bool, CoreError> {
        if origin.id.0 != origin.web_base || origin.revision == 0 || origin.revision > i64::MAX as u64 {
            return Err(invalid("Invalid canonical forge origin identity or revision."));
        }
        let mut conn = self.conn();
        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
        if let Some(old) = origin_on(&tx, &origin.id)? {
            if old == *origin { return Ok(false); }
            if old.provider != origin.provider { return Err(invalid("An existing forge origin cannot change provider.")); }
            if origin.revision <= old.revision { return Err(invalid("Forge origin changes require a newer revision.")); }
        }
        let provider = match origin.provider { ForgeKind::Github => "github", ForgeKind::Gitlab => "gitlab" };
        tx.execute(
            "INSERT INTO forge_origins (origin_id, provider, revision, ca_policy_ref, configuration) VALUES (?1, ?2, ?3, ?4, ?5)
             ON CONFLICT (origin_id) DO UPDATE SET revision = excluded.revision,
             ca_policy_ref = excluded.ca_policy_ref, configuration = excluded.configuration",
            params![origin.id.0, provider, origin.revision as i64, origin.ca_policy.as_ref().map(|policy| &policy.0), serde_json::to_string(origin)?],
        )?;
        // A new API/trust configuration has not been probed yet.
        tx.execute("DELETE FROM forge_origin_probes WHERE origin_id = ?1", [&origin.id.0])?;
        tx.execute("UPDATE forge_repositories SET fetched_ms = 0 WHERE origin_id = ?1", [&origin.id.0])?;
        tx.commit()?;
        Ok(true)
    }

    pub fn forge_origin(&self, id: &ForgeOriginId) -> Result<Option<ForgeOrigin>, CoreError> {
        origin_on(&*self.read()?, id)
    }

    pub fn forge_origins(&self) -> Result<Vec<ForgeOrigin>, CoreError> {
        let conn = self.read()?;
        let mut stmt = conn.prepare("SELECT configuration FROM forge_origins ORDER BY origin_id")?;
        stmt.query_map([], |row| row.get::<_, String>(0))?
            .map(|value| Ok(serde_json::from_str(&value?)?)).collect()
    }

    pub fn forge_origin_probe(&self, origin: &ForgeOriginId) -> Result<Option<ForgeOriginProbe>, CoreError> {
        let value: Option<(String, i64)> = self.read()?.query_row(
            "SELECT observation, checked_ms FROM forge_origin_probes WHERE origin_id = ?1", [&origin.0],
            |row| Ok((row.get(0)?, row.get(1)?)),
        ).optional()?;
        value.map(|(value, checked_ms)| {
            let mut probe: ForgeOriginProbe = serde_json::from_str(&value)?;
            probe.checked_ms = checked_ms;
            Ok(probe)
        }).transpose()
    }

    /// Rejects observations made against an obsolete origin configuration.
    /// Returns semantic changes only; freshness alone does not publish project updates.
    pub fn put_forge_origin_probe(&self, probe: &ForgeOriginProbe, origin_revision: u64) -> Result<bool, CoreError> {
        let mut conn = self.conn();
        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let origin = origin_on(&tx, &probe.origin)?.ok_or_else(|| invalid("Forge origin is not registered."))?;
        if origin.revision != origin_revision { return Err(invalid("Forge origin changed while probing.")); }
        let previous: Option<(String, i64)> = tx.query_row(
            "SELECT observation, checked_ms FROM forge_origin_probes WHERE origin_id = ?1", [&probe.origin.0],
            |row| Ok((row.get(0)?, row.get(1)?)),
        ).optional()?;
        let changed = match previous {
            Some((value, checked_ms)) => {
                if checked_ms > probe.checked_ms { return Ok(false); }
                serde_json::from_str::<ForgeOriginProbe>(&value)? != *probe
            }
            None => true,
        };
        if changed {
            tx.execute(
                "INSERT INTO forge_origin_probes (origin_id, checked_ms, observation) VALUES (?1, ?2, ?3)
                 ON CONFLICT (origin_id) DO UPDATE SET checked_ms = excluded.checked_ms, observation = excluded.observation",
                params![probe.origin.0, probe.checked_ms, serde_json::to_string(probe)?],
            )?;
        } else {
            tx.execute("UPDATE forge_origin_probes SET checked_ms = ?2 WHERE origin_id = ?1 AND checked_ms < ?2", params![probe.origin.0, probe.checked_ms])?;
        }
        tx.commit()?;
        Ok(changed)
    }

    pub fn forge_repository(&self, reference: &ForgeRepositoryRef) -> Result<Option<ForgeRepository>, CoreError> {
        let repository = repository_on(&*self.read()?, &reference.origin, reference.id.provider_id())?;
        if repository.as_ref().is_some_and(|repository| repository.repository != *reference) {
            return Err(invalid("Stored stable repository identity does not match the requested identity."));
        }
        Ok(repository)
    }

    /// Enumerates persisted Fetch-binding candidates in the same order as list_projects.
    /// Callers load the canonical project view lazily and still check its exact remote,
    /// locator and stable identity before granting authority.
    pub fn forge_repository_project_ids(&self, reference: &ForgeRepositoryRef) -> Result<Vec<ProjectId>, CoreError> {
        let conn = self.read()?;
        let provider = match reference.id.provider() { ForgeKind::Github => "github", ForgeKind::Gitlab => "gitlab" };
        let mut statement = conn.prepare_cached(
            "SELECT DISTINCT p.id, p.name FROM project_forge_bindings b
             JOIN forge_origins o ON o.origin_id = b.origin_id
             JOIN projects p ON p.id = b.project_id
             WHERE b.origin_id = ?1 AND b.provider_id = ?2 AND b.direction = 'fetch' AND o.provider = ?3
             ORDER BY p.name, p.id"
        )?;
        statement.query_map(params![reference.origin.0, reference.id.provider_id(), provider], |row| row.get::<_, String>(0))?
            .map(|id| Ok(ProjectId::new(id?))).collect()
    }

    /// Stores parent and fork atomically without selecting either as the review target.
    pub fn put_forge_repository(&self, repository: &ForgeRepository, upstream: Option<&ForgeRepository>, origin_revision: u64) -> Result<bool, CoreError> {
        let mut conn = self.conn();
        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let origin = origin_on(&tx, &repository.repository.origin)?.ok_or_else(|| invalid("Forge origin is not registered."))?;
        if origin.revision != origin_revision { return Err(invalid("Forge origin changed while resolving a repository.")); }
        let mut changed = false;
        let mut out = Collector::default();
        if let Some(upstream) = upstream {
            if repository.upstream.as_ref() != Some(&upstream.repository) {
                return Err(invalid("Fork observation names a different upstream repository."));
            }
            if put_repository_on(&tx, upstream)? {
                changed = true;
                touch_repository_projects(&tx, &upstream.repository, &mut out)?;
            }
        }
        if put_repository_on(&tx, repository)? {
            changed = true;
            touch_repository_projects(&tx, &repository.repository, &mut out)?;
        }
        self.commit(tx, out, crate::store::now_ms())?;
        Ok(changed)
    }

    /// Local rediscovery cannot downgrade an existing stable association to unresolved.
    /// An explicit change of origin establishes a different association.
    pub fn bind_forge_remote(&self, binding: &ForgeRemoteBinding) -> Result<bool, CoreError> {
        if binding.remote.is_empty() || binding.locator_key.is_empty()
            || binding.locator_key.contains(['@', '?', '#']) || binding.locator_key.contains("://")
            || binding.locator_key.chars().any(char::is_control)
        { return Err(invalid("Remote association requires a credential-free transport locator.")); }
        let mut conn = self.conn();
        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let origin = origin_on(&tx, &binding.origin)?.ok_or_else(|| invalid("Forge origin is not registered."))?;
        if let Some(stable) = &binding.stable {
            let repository = repository_on(&tx, &binding.origin, stable.provider_id())?;
            if stable.provider() != origin.provider || repository.as_ref().map(|r| &r.repository.id) != Some(stable) {
                return Err(invalid("Remote association has no matching stored stable repository."));
            }
        }
        let changed = tx.execute(
            "INSERT INTO project_forge_bindings (project_id, remote, direction, locator_key, origin_id, provider_id)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6) ON CONFLICT (project_id, remote, direction, locator_key)
             DO UPDATE SET origin_id = excluded.origin_id, provider_id = excluded.provider_id
             WHERE project_forge_bindings.origin_id != excluded.origin_id
                OR (excluded.provider_id IS NOT NULL AND project_forge_bindings.provider_id IS NOT excluded.provider_id)",
            params![binding.project_id.as_str(), binding.remote, binding.direction.as_str(), binding.locator_key,
                binding.origin.0, binding.stable.as_ref().map(StableRepositoryId::provider_id)],
        )? != 0;
        let mut out = Collector::default();
        if changed && tx.prepare_cached("SELECT EXISTS(SELECT 1 FROM projects WHERE id = ?1)")?
            .query_row([binding.project_id.as_str()], |row| row.get::<_, bool>(0))? {
            out.touch_project(&binding.project_id);
        }
        self.commit(tx, out, crate::store::now_ms())?;
        Ok(changed)
    }

    pub fn forge_remote_binding(&self, project: &ProjectId, remote: &str, direction: ForgeRemoteDirection, locator_key: &str) -> Result<Option<ForgeRemoteBinding>, CoreError> {
        let conn = self.read()?;
        let row = remote_binding_on(&conn, project.as_str(), remote, direction, locator_key)?;
        row.map(|(origin, provider_id, _)| {
            let stable = provider_id.map(|id| {
                repository_on(&conn, &origin, &id)?.map(|repository| repository.repository.id)
                    .ok_or_else(|| invalid("Stable repository association is missing."))
            }).transpose()?;
            Ok(ForgeRemoteBinding { project_id: project.clone(), remote: remote.into(), direction,
                locator_key: locator_key.into(), origin, stable })
        }).transpose()
    }

    /// Enriches the current view only after the owning host confirmed this locator.
    /// Historical event JSON and preference keys remain unchanged.
    pub fn enrich_forge_identity(&self, project: &ProjectId, identity: &mut RepositoryIdentity) -> Result<(), CoreError> {
        enrich_forge_identity_on(&*self.read()?, project.as_str(), identity)
    }

    pub fn has_forge_review_context(&self, thread: &crate::ThreadId) -> Result<bool, CoreError> {
        Ok(self.read()?.query_row("SELECT EXISTS(SELECT 1 FROM thread_forge_bindings WHERE thread_id = ?1)",
            [thread.as_str()], |row| row.get(0))?)
    }

    /// Stable associations survive path changes. Historical tuples remain literal.
    pub fn forge_review_context_matches(
        &self, thread: &crate::ThreadId, project: Option<&ProjectId>,
        target: &RepositoryIdentity, head: &RepositoryIdentity, branch: &str,
    ) -> Result<bool, CoreError> {
        let conn = self.read()?;
        if let (Some(target_ref), Some(head_ref)) = (target.repository_ref(), head.repository_ref()) {
            let stored: Option<(String, String, String)> = conn.query_row(
                "SELECT target, head, branch FROM thread_forge_bindings WHERE thread_id = ?1", [thread.as_str()],
                |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
            ).optional()?;
            if let Some((target, head, stored_branch)) = stored {
                return Ok(stored_branch == branch
                    && serde_json::from_str::<ForgeRepositoryRef>(&target)? == target_ref
                    && serde_json::from_str::<ForgeRepositoryRef>(&head)? == head_ref);
            }
        }
        let stored: Option<String> = conn.query_row(
            "SELECT review_context FROM thread_forge WHERE thread_id = ?1", [thread.as_str()], |row| row.get(0),
        ).optional()?.flatten();
        let Some(stored) = stored else { return Ok(false); };
        let (old_target, old_head, old_branch): (String, String, String) = serde_json::from_str(&stored)?;
        if old_branch != branch { return Ok(false); }
        let equivalent = |old: &str, identity: &RepositoryIdentity, direction: ForgeRemoteDirection| -> Result<bool, CoreError> {
            if old == identity.key { return Ok(true); }
            let (Some(project), Some(reference)) = (project, identity.repository_ref()) else { return Ok(false); };
            Ok(conn.query_row(
                "SELECT EXISTS(SELECT 1 FROM project_forge_bindings WHERE project_id = ?1 AND direction = ?2
                 AND locator_key = ?3 AND origin_id = ?4 AND provider_id = ?5)",
                params![project.as_str(), direction.as_str(), old, reference.origin.0, reference.id.provider_id()],
                |row| row.get(0),
            )?)
        };
        Ok(equivalent(&old_target, target, ForgeRemoteDirection::Fetch)?
            && equivalent(&old_head, head, ForgeRemoteDirection::Push)?)
    }

    /// Called only after the live local review context passes publication guards.
    pub fn bind_forge_review_context(
        &self, thread: &crate::ThreadId, target: &RepositoryIdentity, head: &RepositoryIdentity, branch: &str,
    ) -> Result<bool, CoreError> {
        let (Some(target), Some(head)) = (target.repository_ref(), head.repository_ref()) else {
            return Ok(self.conn().execute("DELETE FROM thread_forge_bindings WHERE thread_id = ?1", [thread.as_str()])? != 0);
        };
        let target = serde_json::to_string(&target)?;
        let head = serde_json::to_string(&head)?;
        Ok(self.conn().execute(
            "INSERT INTO thread_forge_bindings (thread_id, target, head, branch) VALUES (?1, ?2, ?3, ?4)
             ON CONFLICT (thread_id) DO UPDATE SET target = excluded.target, head = excluded.head, branch = excluded.branch
             WHERE thread_forge_bindings.target != excluded.target OR thread_forge_bindings.head != excluded.head
                OR thread_forge_bindings.branch != excluded.branch", params![thread.as_str(), target, head, branch],
        )? != 0)
    }

    /// Called on actual project removal, never during projection replay.
    pub fn remove_forge_bindings(&self, project: &ProjectId) -> Result<(), CoreError> {
        self.conn().execute("DELETE FROM project_forge_bindings WHERE project_id = ?1", [project.as_str()])?;
        Ok(())
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use std::collections::BTreeMap;
    use super::*;
    use crate::{CommandId, events::DecidedEvent};

    fn origin() -> ForgeOrigin {
        ForgeOrigin { artifact_registry_base: None, id: ForgeOriginId("https://git.example".into()), provider: ForgeKind::Gitlab,
        web_base: "https://git.example".into(), rest_base: "https://git.example/api/v4".into(),
        graphql_base: Some("https://git.example/api/graphql".into()), ca_policy: None, revision: 1, }
    }

    fn repository(id: &str, path: &str, fetched_ms: i64) -> ForgeRepository {
        ForgeRepository {
            repository: ForgeRepositoryRef { origin: origin().id, id: StableRepositoryId::Gitlab { project_id: id.into() } },
            path: path.into(), web_url: format!("https://git.example/{path}"),
            default_branch: Some("main".into()), upstream: None, fetched_ms,
        }
    }

    fn stored_identity(core: &Core, project: &ProjectId) -> String {
        core.conn().query_row("SELECT repository FROM project_forge WHERE project_id = ?1", [project.as_str()], |row| row.get(0)).unwrap()
    }

    fn event_payloads(core: &Core) -> Vec<String> {
        let conn = core.conn();
        let mut statement = conn.prepare("SELECT payload FROM events ORDER BY seq").unwrap();
        statement.query_map([], |row| row.get(0)).unwrap().collect::<Result<_, _>>().unwrap()
    }

    #[test]
    fn repository_candidates_are_scoped_ordered_and_survive_replay() {
        let core = Core::open_in_memory().unwrap();
        core.put_forge_origin(&origin()).unwrap();
        let mut other_origin = origin();
        other_origin.id = ForgeOriginId("https://other.example".into());
        other_origin.web_base = other_origin.id.0.clone();
        other_origin.rest_base = "https://other.example/api/v4".into();
        core.put_forge_origin(&other_origin).unwrap();
        let target = repository("37", "Group/Repo", 1);
        core.put_forge_repository(&target, None, 1).unwrap();
        let mut other = target.clone();
        other.repository.origin = other_origin.id;
        core.put_forge_repository(&other, None, 1).unwrap();
        let github = ForgeRepository {
            repository: ForgeRepositoryRef { origin: ForgeOriginId("https://github.com".into()),
                id: StableRepositoryId::Github { repository_id: "37".into(), node_id: "R_37".into() } },
            path: "Group/Repo".into(), web_url: "https://github.com/Group/Repo".into(),
            default_branch: None, upstream: None, fetched_ms: 1,
        };
        core.put_forge_repository(&github, None, 1).unwrap();
        let identity = RepositoryIdentity {
            forge: Some(ForgeKind::Gitlab), host: "git.example".into(), path: target.path.clone(),
            remote: "origin".into(), key: "git.example/group/repo".into(), web_url: Some(target.web_url.clone()),
            origin: Some(target.repository.origin.clone()), stable: Some(target.repository.id.clone()),
        };
        for (id, name) in [("z", "Same"), ("a", "Same"), ("first", "First"),
            ("push", "Before"), ("unresolved", "Before"), ("other-origin", "Before"),
            ("other-provider", "Before"), ("unbound", "Before"), ("deleted", "Before")] {
            let project = ProjectId::new(id);
            core.apply(None, &CommandId::generate(), vec![
                DecidedEvent::ProjectAdded { project_id: project.clone(), name: name.into(),
                    path: format!("/fixture/{id}"), is_git: true, default_branch: None },
                DecidedEvent::ProjectRepositorySet { project_id: project.clone(), repository: Some(identity.clone()) },
            ], vec![]).unwrap();
            if id == "unbound" { continue; }
            let reference = match id { "other-origin" => &other.repository, "other-provider" => &github.repository, _ => &target.repository };
            let mut binding = ForgeRemoteBinding {
                project_id: project, remote: identity.remote.clone(),
                direction: if id == "push" { ForgeRemoteDirection::Push } else { ForgeRemoteDirection::Fetch },
                locator_key: identity.key.clone(), origin: reference.origin.clone(),
                stable: if id == "unresolved" { None } else { Some(reference.id.clone()) },
            };
            core.bind_forge_remote(&binding).unwrap();
            if id == "a" {
                binding.remote = "second-fetch".into();
                core.bind_forge_remote(&binding).unwrap();
            }
        }
        core.apply(None, &CommandId::generate(), vec![DecidedEvent::ProjectRemoved { project_id: ProjectId::new("deleted") }], vec![]).unwrap();
        let expected = vec![ProjectId::new("first"), ProjectId::new("a"), ProjectId::new("z")];
        // Valid JSON with an invalid DTO makes accidental unrelated projection loads fail.
        core.conn().execute("UPDATE project_forge SET repository = '{}' WHERE project_id IN ('push', 'unresolved', 'other-origin', 'other-provider', 'unbound')", []).unwrap();
        assert!(core.project(&ProjectId::new("unbound")).is_err());
        assert_eq!(core.forge_repository_project_ids(&target.repository).unwrap(), expected);
        assert_eq!(core.forge_repository_project_ids(&other.repository).unwrap(), vec![ProjectId::new("other-origin")]);
        assert_eq!(core.forge_repository_project_ids(&github.repository).unwrap(), vec![ProjectId::new("other-provider")]);
        let wrong_provider = ForgeRepositoryRef { origin: target.repository.origin.clone(), id: github.repository.id.clone() };
        assert!(core.forge_repository_project_ids(&wrong_provider).unwrap().is_empty());
        core.rebuild_projections().unwrap();
        let moved = repository("37", "Transferred/Renamed", 2);
        core.put_forge_repository(&moved, None, 1).unwrap();
        assert_eq!(core.project(&expected[0]).unwrap().repository.unwrap().path, moved.path);
        core.rebuild_projections().unwrap();
        assert_eq!(core.forge_repository_project_ids(&target.repository).unwrap(), expected);
        assert_eq!(core.project(&expected[0]).unwrap().repository.unwrap().path, moved.path);
        core.remove_forge_bindings(&expected[0]).unwrap();
        assert_eq!(core.forge_repository_project_ids(&target.repository).unwrap(), expected[1..]);
    }

    #[test]
    fn registry_survives_replay_restart_and_rename_without_rewriting_history() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("registry.sqlite");
        let project = ProjectId::new("project");
        let old_identity: RepositoryIdentity = serde_json::from_value(serde_json::json!({
            "forge": "gitlab", "host": "git.example", "path": "Old/Repo", "remote": "origin",
            "key": "git.example/old/repo", "web_url": "https://git.example/Old/Repo"
        })).unwrap();
        assert!(old_identity.origin.is_none() && old_identity.stable.is_none());
        let moved = repository("37", "New/Sub/Renamed", 200);
        let mut expected = old_identity.clone();
        expected.origin = Some(origin().id);
        expected.stable = Some(moved.repository.id.clone());
        expected.path = moved.path.clone();
        expected.web_url = Some(moved.web_url.clone());
        {
            let core = Core::open(&path).unwrap();
            core.apply(None, &CommandId::generate(), vec![
                DecidedEvent::ProjectAdded { project_id: project.clone(), name: "project".into(), path: "/fixture/project".into(), is_git: true, default_branch: Some("main".into()) },
                DecidedEvent::ProjectRepositorySet { project_id: project.clone(), repository: Some(old_identity.clone()) },
            ], vec![]).unwrap();
            let historical = stored_identity(&core, &project);
            let history = event_payloads(&core);
            assert!(core.put_forge_origin(&origin()).unwrap());
            assert!(!core.put_forge_origin(&origin()).unwrap());
            let old = repository("37", "Old/Repo", 100);
            assert!(core.put_forge_repository(&old, None, 1).unwrap());
            let binding = ForgeRemoteBinding { project_id: project.clone(), remote: "origin".into(), direction: ForgeRemoteDirection::Fetch,
                locator_key: old_identity.key.clone(), origin: origin().id, stable: Some(old.repository.id.clone()) };
            let before = core.head().unwrap();
            let notices = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
            let observed = notices.clone();
            core.set_journal_hook(std::sync::Arc::new(move |entries| { observed.fetch_add(entries.len(), std::sync::atomic::Ordering::SeqCst); }));
            assert!(core.bind_forge_remote(&binding).unwrap());
            assert!(!core.bind_forge_remote(&binding).unwrap());
            let mut unresolved = binding.clone();
            unresolved.stable = None;
            assert!(!core.bind_forge_remote(&unresolved).unwrap());
            assert!(core.put_forge_repository(&moved, None, 1).unwrap());
            assert!(!core.put_forge_repository(&old, None, 1).unwrap());
            let mut fresh = moved.clone();
            fresh.fetched_ms = 300;
            assert!(!core.put_forge_repository(&fresh, None, 1).unwrap());
            assert_eq!(core.project(&project).unwrap().repository, Some(expected.clone()));
            assert_eq!(core.list_projects().unwrap()[0].repository, Some(expected.clone()));
            assert_eq!(stored_identity(&core, &project), historical);
            assert_eq!(event_payloads(&core), history);
            let entries = core.journal_after(before, crate::journal::JournalFilter::Shell, 8).unwrap();
            assert!(matches!(entries.as_slice(), [crate::journal::JournalEntry::Project { project_id: first, .. }, crate::journal::JournalEntry::Project { project_id: second, .. }] if first == &project && second == &project));
            assert_eq!(notices.load(std::sync::atomic::Ordering::SeqCst), 2, "binding and transfer wake streams; age-only refresh does not");
            core.rebuild_projections().unwrap();
            assert_eq!(core.forge_remote_binding(&project, "origin", ForgeRemoteDirection::Fetch, &old_identity.key).unwrap(), Some(binding));
            assert_eq!(core.project(&project).unwrap().repository, Some(expected.clone()));
            assert_eq!(stored_identity(&core, &project), historical);
            assert_eq!(event_payloads(&core), history);
        }
        let core = Core::open(&path).unwrap();
        assert_eq!(core.forge_repository(&moved.repository).unwrap().unwrap().fetched_ms, 300);
        let mut current = old_identity.clone();
        core.enrich_forge_identity(&project, &mut current).unwrap();
        assert_eq!(current.path, "New/Sub/Renamed");
        assert_eq!(current.stable, Some(moved.repository.id));
        assert_eq!(current.key, old_identity.key);
        assert_eq!(core.project(&project).unwrap().repository, Some(expected));
        assert_eq!(stored_identity(&core, &project), serde_json::to_string(&old_identity).unwrap());
    }

    #[test]
    fn project_views_do_not_treat_historical_or_mismatched_bindings_as_native_authority() {
        let core = Core::open_in_memory().unwrap();
        let project = ProjectId::new("projection-project");
        core.put_forge_origin(&origin()).unwrap();
        let repository = repository("37", "Moved/Repo", 1);
        core.put_forge_repository(&repository, None, 1).unwrap();
        let historical = RepositoryIdentity {
            forge: Some(ForgeKind::Gitlab), host: "git.example".into(), path: "Old/Repo".into(),
            key: "ssh-alias/old/repo".into(), remote: "origin".into(), web_url: Some("https://git.example/Old/Repo".into()),
            origin: Some(origin().id), stable: Some(repository.repository.id.clone()),
        };
        core.apply(None, &CommandId::generate(), vec![
            DecidedEvent::ProjectAdded { project_id: project.clone(), name: "local".into(), path: "/fixture/local".into(), is_git: true, default_branch: None },
            DecidedEvent::ProjectRepositorySet { project_id: project.clone(), repository: Some(historical.clone()) },
        ], vec![]).unwrap();
        let stored = stored_identity(&core, &project);
        let local = core.project(&project).unwrap();
        assert!(local.is_git);
        assert_eq!(local.path, "/fixture/local");
        assert!(local.repository.unwrap().repository_ref().is_none(), "historical native fields alone grant no authority");
        let mut binding = ForgeRemoteBinding { project_id: project.clone(), remote: "origin".into(), direction: ForgeRemoteDirection::Fetch,
            locator_key: "ssh-alias/other/repo".into(), origin: origin().id, stable: Some(repository.repository.id.clone()) };
        core.bind_forge_remote(&binding).unwrap();
        assert!(core.project(&project).unwrap().repository.unwrap().repository_ref().is_none());
        binding.locator_key = historical.key.clone();
        core.bind_forge_remote(&binding).unwrap();
        let current = core.project(&project).unwrap().repository.unwrap();
        assert_eq!(current.repository_ref(), Some(repository.repository));
        assert_eq!(current.path, "Moved/Repo");
        assert_eq!(current.key, historical.key);
        let mut mismatched = historical.clone();
        mismatched.forge = Some(ForgeKind::Github);
        core.apply(None, &CommandId::generate(), vec![DecidedEvent::ProjectRepositorySet { project_id: project.clone(), repository: Some(mismatched) }], vec![]).unwrap();
        assert!(core.project(&project).unwrap().repository.unwrap().repository_ref().is_none());
        let mut mismatched = historical.clone();
        mismatched.origin = Some(ForgeOriginId("https://other.example".into()));
        core.apply(None, &CommandId::generate(), vec![DecidedEvent::ProjectRepositorySet { project_id: project.clone(), repository: Some(mismatched) }], vec![]).unwrap();
        assert!(core.project(&project).unwrap().repository.unwrap().repository_ref().is_none());
        core.apply(None, &CommandId::generate(), vec![DecidedEvent::ProjectRepositorySet { project_id: project.clone(), repository: Some(historical) }], vec![]).unwrap();
        core.remove_forge_bindings(&project).unwrap();
        assert!(core.project(&project).unwrap().repository.unwrap().repository_ref().is_none());
        assert_eq!(stored_identity(&core, &project), stored);
    }

    #[test]
    fn probe_age_is_persisted_without_semantic_change_and_stale_revisions_fail() {
        let core = Core::open_in_memory().unwrap();
        let mut origin = origin();
        core.put_forge_origin(&origin).unwrap();
        let mut probe = ForgeOriginProbe { origin: origin.id.clone(), checked_ms: 100, version: Some("18.0".into()),
            api_version: Some("v4".into()), capabilities: BTreeMap::new(), limitations: vec![] };
        assert!(core.put_forge_origin_probe(&probe, 1).unwrap());
        probe.checked_ms = 200;
        assert!(!core.put_forge_origin_probe(&probe, 1).unwrap());
        assert_eq!(core.forge_origin_probe(&origin.id).unwrap().unwrap().checked_ms, 200);
        let repository = repository("37", "Group/Repo", 200);
        core.put_forge_repository(&repository, None, 1).unwrap();
        origin.revision = 2;
        origin.rest_base = "https://git.example/new/api/v4".into();
        assert!(core.put_forge_origin(&origin).unwrap());
        assert!(core.forge_origin_probe(&origin.id).unwrap().is_none());
        assert_eq!(core.forge_repository(&repository.repository).unwrap().unwrap().fetched_ms, 0);
        assert!(core.put_forge_origin_probe(&probe, 1).is_err());
        assert!(core.put_forge_repository(&repository, None, 1).is_err());
    }

    #[test]
    fn fork_bindings_and_ca_references_are_not_disposable_cache() {
        let core = Core::open_in_memory().unwrap();
        let policy = ForgeCaPolicyRef(format!("sha256:{}", "a".repeat(64)));
        assert!(core.put_forge_ca_policy(&policy, b"validated public CA bytes").unwrap());
        assert!(!core.put_forge_ca_policy(&policy, b"validated public CA bytes").unwrap());
        assert!(core.put_forge_ca_policy(&policy, b"different bytes").is_err());
        let mut origin = origin();
        origin.ca_policy = Some(policy.clone());
        core.put_forge_origin(&origin).unwrap();
        let upstream = repository("37", "Group/Repo", 1);
        let mut fork = repository("38", "User/Fork", 1);
        fork.upstream = Some(upstream.repository.clone());
        core.put_forge_repository(&fork, Some(&upstream), 1).unwrap();
        let project = ProjectId::new("project");
        for (direction, repository) in [(ForgeRemoteDirection::Fetch, &upstream), (ForgeRemoteDirection::Push, &fork)] {
            core.bind_forge_remote(&ForgeRemoteBinding { project_id: project.clone(), remote: "origin".into(), direction,
                locator_key: format!("git.example/{}", repository.path.to_lowercase()), origin: origin.id.clone(), stable: Some(repository.repository.id.clone()) }).unwrap();
        }
        core.rebuild_projections().unwrap();
        assert_eq!(core.forge_ca_policy(&policy).unwrap().unwrap(), b"validated public CA bytes");
        assert_eq!(core.forge_repository(&fork.repository).unwrap().unwrap().upstream, Some(upstream.repository.clone()));
        assert_eq!(core.forge_remote_binding(&project, "origin", ForgeRemoteDirection::Fetch, "git.example/group/repo").unwrap().unwrap().stable, Some(upstream.repository.id));
        assert_eq!(core.forge_remote_binding(&project, "origin", ForgeRemoteDirection::Push, "git.example/user/fork").unwrap().unwrap().stable, Some(fork.repository.id));
    }

    #[test]
    fn stable_review_associations_preserve_branch_links_after_transfer_and_replay() {
        let core = Core::open_in_memory().unwrap();
        let project = ProjectId::new("project");
        let thread = crate::ThreadId::new("thread");
        core.put_forge_origin(&origin()).unwrap();
        core.apply(Some(&thread), &CommandId::generate(), vec![
            DecidedEvent::ProjectAdded { project_id: project.clone(), name: "project".into(), path: "/fixture/project".into(), is_git: true, default_branch: Some("main".into()) },
            DecidedEvent::ThreadCreated { project_id: Some(project.clone()), title: "identity".into(),
                workspace: noli_ui_api::Workspace { kind: noli_ui_api::WorkspaceKind::Checkout, path: "/fixture/project".into(), branch: Some("feature".into()), base: None },
                settings: noli_ui_api::ThreadSettings { approval: noli_ui_api::ApprovalMode::AgentDefault, model: None, thinking: None, profile: None, auto_compaction: None, extended_context: None, prewalk: None } },
            DecidedEvent::ThreadReviewContextObserved { target_key: "git.example/old/repo".into(), head_key: "git.example/user/fork".into(), branch: "feature".into() },
            DecidedEvent::ChangeLinked { forge: ForgeKind::Gitlab, host: "git.example".into(), repository: "Old/Repo".into(), number: 1, link: noli_ui_api::ChangeLinkSource::Branch, url: Some("https://git.example/Old/Repo/-/merge_requests/1".into()) },
        ], vec![]).unwrap();
        let identity = |repository: &ForgeRepository, remote: &str| RepositoryIdentity {
            forge: Some(ForgeKind::Gitlab), origin: Some(repository.repository.origin.clone()), stable: Some(repository.repository.id.clone()),
            host: "git.example".into(), path: repository.path.clone(), remote: remote.into(),
            key: format!("git.example/{}", repository.path.to_lowercase()), web_url: Some(repository.web_url.clone()),
        };
        let upstream = repository("37", "Old/Repo", 1);
        let fork = repository("38", "User/Fork", 1);
        core.put_forge_repository(&upstream, None, 1).unwrap();
        core.put_forge_repository(&fork, None, 1).unwrap();
        let target = identity(&upstream, "upstream");
        let head = identity(&fork, "origin");
        assert!(core.forge_review_context_matches(&thread, Some(&project), &target, &head, "feature").unwrap());
        assert!(core.bind_forge_review_context(&thread, &target, &head, "feature").unwrap());
        assert!(!core.bind_forge_review_context(&thread, &target, &head, "feature").unwrap());
        let moved = repository("37", "Transferred/Renamed", 2);
        core.put_forge_repository(&moved, None, 1).unwrap();
        let target = identity(&moved, "upstream");
        assert!(core.forge_review_context_matches(&thread, Some(&project), &target, &head, "feature").unwrap());
        core.rebuild_projections().unwrap();
        assert!(core.forge_review_context_matches(&thread, Some(&project), &target, &head, "feature").unwrap());
        assert!(core.review_context_matches(&thread, "git.example/old/repo", "git.example/user/fork", "feature").unwrap());
        let links = core.change_links(&thread).unwrap();
        assert_eq!(links.len(), 1);
        assert_eq!(links[0].repository, "Old/Repo");
        let different_head = identity(&repository("39", "User/Other", 3), "origin");
        assert!(!core.forge_review_context_matches(&thread, Some(&project), &target, &different_head, "feature").unwrap());
    }

    #[test]
    fn upstream_renames_invalidate_observations_without_retargeting_the_fork() {
        let core = Core::open_in_memory().unwrap();
        core.put_forge_origin(&origin()).unwrap();
        let upstream = repository("37", "Group/Repo", 1);
        let mut fork = repository("38", "User/Fork", 1);
        fork.upstream = Some(upstream.repository.clone());
        assert!(core.put_forge_repository(&fork, Some(&upstream), 1).unwrap());
        let mut moved = repository("37", "Transferred/Repo", 2);
        fork.fetched_ms = 2;
        assert!(core.put_forge_repository(&fork, Some(&moved), 1).unwrap());
        assert_eq!(core.forge_repository(&upstream.repository).unwrap().unwrap().path, "Transferred/Repo");
        assert_eq!(core.forge_repository(&fork.repository).unwrap().unwrap().path, "User/Fork");
        assert_eq!(core.forge_repository(&fork.repository).unwrap().unwrap().upstream, Some(upstream.repository));
        moved.fetched_ms = 3;
        fork.fetched_ms = 3;
        assert!(!core.put_forge_repository(&fork, Some(&moved), 1).unwrap());
    }

}
