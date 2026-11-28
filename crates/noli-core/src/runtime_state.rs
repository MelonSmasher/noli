//! Native state relocation is an append-only decision, replayed with projections.
use std::path::Path;
use noli_protocol::{Operation, ResumeHandle};
use rusqlite::{Connection, OptionalExtension, params};
use crate::{CommandId, Core, CoreError, DecidedEvent};

impl Core {
    /// Idempotently moves every managed binding and pending resume to a new generation.
    pub fn remap_resume_paths(&self, old_root: &Path, new_root: &Path) -> Result<(), CoreError> {
        if !old_root.is_absolute() || !new_root.is_absolute() {
            return Err(CoreError::conflict("runtime.root", "Runtime roots must be absolute."));
        }
        let old_root = old_root.to_str().ok_or_else(|| CoreError::conflict("runtime.root", "Runtime root must be UTF-8."))?;
        let new_root = new_root.to_str().ok_or_else(|| CoreError::conflict("runtime.root", "Runtime root must be UTF-8."))?;
        self.apply(None, &CommandId::generate(), vec![DecidedEvent::RuntimeStateRelocated { old_root: old_root.into(), new_root: new_root.into() }], Vec::new())?;
        Ok(())
    }

    pub fn profile_native_bindings(&self, profile: &str) -> Result<Vec<(String, String, String, serde_json::Value)>, CoreError> {
        profile_bindings(&*self.read()?, profile)
    }
}
fn relocate(handle: &mut ResumeHandle, old_root: &Path, new_root: &Path) -> bool {
    let Some(path) = handle.0.get("sessionFile").and_then(|v| v.as_str()) else { return false; };
    let Ok(suffix) = Path::new(path).strip_prefix(old_root) else { return false; };
    let replacement = new_root.join(suffix);
    let Some(replacement) = replacement.to_str() else { return false; };
    handle.0["sessionFile"] = replacement.into();
    true
}
pub(crate) fn project_relocation(conn: &Connection, old_root: &str, new_root: &str) -> Result<bool, CoreError> {
    let old_root = Path::new(old_root);
    let new_root = Path::new(new_root);
    let rows = {
        let mut statement = conn.prepare("SELECT id, resume_handle FROM bindings")?;
        statement.query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)))?.collect::<Result<Vec<_>, _>>()?
    };
    for (id, json) in rows {
        let mut handle: ResumeHandle = serde_json::from_str(&json)?;
        if relocate(&mut handle, old_root, new_root) {
            conn.execute("UPDATE bindings SET resume_handle = ?2 WHERE id = ?1", params![id, serde_json::to_string(&handle)?])?;
        }
    }
    let rows = {
        let mut statement = conn.prepare("SELECT id, payload FROM operations WHERE state IN ('pending', 'dispatch_started') AND kind = 'resume'")?;
        statement.query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)))?.collect::<Result<Vec<_>, _>>()?
    };
    for (id, json) in rows {
        let mut operation: Operation = serde_json::from_str(&json)?;
        if let Operation::Resume { handle, .. } = &mut operation
            && relocate(handle, old_root, new_root)
        {
            conn.execute("UPDATE operations SET payload = ?2 WHERE id = ?1", params![id, serde_json::to_string(&operation)?])?;
        }
    }
    let stored: Option<String> = conn.query_row("SELECT settings FROM app_settings WHERE id = 1", [], |row| row.get(0)).optional()?;
    let mut changed = false;
    if let Some(json) = stored {
        let mut settings: crate::ServerSettings = serde_json::from_str(&json)?;
        for profile in &mut settings.omp.profiles {
            if profile.source != noli_ui_api::OmpProfileSource::Managed { continue; }
            for overlay in &mut profile.config_files {
                if let Ok(relative) = Path::new(overlay).strip_prefix(old_root) {
                    *overlay = new_root.join(relative).to_str().ok_or_else(|| CoreError::conflict("runtime.root", "Relocated overlay is not UTF-8."))?.into();
                    changed = true;
                }
            }
        }
        if changed { conn.execute("UPDATE app_settings SET settings = ?1 WHERE id = 1", [serde_json::to_string(&settings)?])?; }
    }
    Ok(changed)
}

fn profile_bindings(conn: &Connection, profile: &str) -> Result<Vec<(String, String, String, serde_json::Value)>, CoreError> {
    let mut statement = conn.prepare("SELECT b.id, b.thread_id, b.native_session_id, b.resume_handle FROM bindings b JOIN threads t ON t.id = b.thread_id WHERE COALESCE(t.profile, 'default') = ?1 ORDER BY b.id")?;
    let rows = statement.query_map([profile], |row| Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?, row.get::<_, String>(2)?, row.get::<_, String>(3)?)))?;
    rows.map(|row| {
        let (binding, thread, native, json) = row?;
        Ok((binding, thread, native, serde_json::from_str(&json)?))
    }).collect()
}

/// Read-only compatibility for existing `runtime.profile_imported` journal events.
/// Rebuilding projections must preserve historical handles and managed settings.
pub(crate) fn project_profile_import(conn: &Connection, profile: &str, bindings: &[(String, String, String, serde_json::Value)], overlays: &[String]) -> Result<Vec<String>, CoreError> {
    let current = profile_bindings(conn, profile)?;
    if current.len() != bindings.len() || current.iter().any(|(id, thread, native, _)|
        !bindings.iter().any(|(new_id, new_thread, new_native, _)| id == new_id && thread == new_thread && native == new_native)) {
        return Err(CoreError::conflict("migration.changed", "Native binding identities changed after import preview."));
    }
    let json: Option<String> = conn.query_row("SELECT settings FROM app_settings WHERE id = 1", [], |row| row.get(0)).optional()?;
    let mut settings: crate::ServerSettings = json.map(|json| serde_json::from_str(&json)).transpose()?.unwrap_or_default();
    let config = settings.omp.profiles.iter_mut().find(|value| value.id == profile)
        .ok_or_else(|| CoreError::conflict("migration.profile", "Import profile no longer exists."))?;
    config.source = noli_ui_api::OmpProfileSource::Managed;
    config.config_files = overlays.to_vec();
    conn.execute("INSERT INTO app_settings(id, settings) VALUES (1, ?1) ON CONFLICT(id) DO UPDATE SET settings = excluded.settings", [serde_json::to_string(&settings)?])?;
    for (id, thread, native, handle) in bindings {
        if handle.get("sessionId").and_then(|value| value.as_str()) != Some(native.as_str()) || handle.get("sessionFile").and_then(|value| value.as_str()).is_none() {
            return Err(CoreError::conflict("migration.handle", "Native import handle does not match the preserved identity."));
        }
        conn.execute("UPDATE bindings SET resume_handle = ?2 WHERE id = ?1", params![id, serde_json::to_string(handle)?])?;
        let mut operations = conn.prepare("SELECT id,payload FROM operations WHERE binding_id = ?1 AND state IN ('pending','dispatch_started') AND kind = 'resume'")?;
        let pending = operations.query_map([id], |row| Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?)))?.collect::<Result<Vec<_>, _>>()?;
        for (operation_id, json) in pending {
            let mut operation: Operation = serde_json::from_str(&json)?;
            if let Operation::Resume { handle: previous, .. } = &mut operation {
                previous.0 = handle.clone();
                conn.execute("UPDATE operations SET payload = ?2 WHERE id = ?1", params![operation_id, serde_json::to_string(&operation)?])?;
            }
        }
        let _ = thread;
    }
    Ok(bindings.iter().map(|(_, thread, _, _)| thread.clone()).collect())
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn historical_profile_import_event_replays_preserved_native_identity() {
        let core = Core::open_in_memory().unwrap();
        let thread = crate::ThreadId::new("historical-thread");
        let binding = crate::BindingId::new("historical-binding");
        let mut settings = core.settings().unwrap().0;
        settings.omp.profiles[0].source = noli_ui_api::OmpProfileSource::AgentDir { path: "/original/agent".into() };
        core.apply(None, &CommandId::generate(), vec![DecidedEvent::SettingsChanged { settings }], vec![]).unwrap();
        core.decide(&thread, &[
            DecidedEvent::ThreadCreated { project_id: None, title: "Existing conversation".into(), workspace: noli_ui_api::Workspace { kind: noli_ui_api::WorkspaceKind::Temporary, path: "/workspace".into(), branch: None, base: None }, settings: noli_ui_api::ThreadSettings { prewalk: None, auto_compaction: None, extended_context: None, approval: noli_ui_api::ApprovalMode::AgentDefault, model: None, thinking: None, profile: None } },
            DecidedEvent::BindingActivated { binding_id: binding.clone(), session: noli_protocol::NativeSessionId::new("native-stable"), handle: ResumeHandle(serde_json::json!({"sessionId":"native-stable","sessionFile":"/original/agent/sessions/stable.jsonl"})), parent: None, branched_from: None },
        ]).unwrap();
        let handle = serde_json::json!({"sessionId":"native-stable","sessionFile":"/private/agent/sessions/stable.jsonl"});
        let event: DecidedEvent = serde_json::from_value(serde_json::json!({"kind":"runtime.profile_imported","profile":"default","bindings":[[binding.as_str(),thread.as_str(),"native-stable",handle]],"overlays":["/private/agent/overlays/config.yml"]})).unwrap();
        core.apply(None, &CommandId::generate(), vec![event], vec![]).unwrap();
        core.rebuild_projections().unwrap();
        let retained = core.active_binding(&thread).unwrap().unwrap();
        assert_eq!(retained.id, binding);
        assert_eq!(retained.session.as_str(), "native-stable");
        assert_eq!(retained.handle.0, handle);
        let settings = core.settings().unwrap().0;
        let profile = settings.omp.profile(Some("default")).unwrap();
        assert_eq!(profile.source, noli_ui_api::OmpProfileSource::Managed);
        assert_eq!(profile.config_files, ["/private/agent/overlays/config.yml"]);
    }
}
