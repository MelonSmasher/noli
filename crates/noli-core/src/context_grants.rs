//! Durable scoped capabilities: tokens describe references; only pre-imported
//! capabilities bound at submission authorize confirmed, on-path user turns.
use crate::{BindingId, Core, CoreError, ThreadId};
use noli_ui_api::{ReferenceDestination, ThreadReferenceGrant};
use rusqlite::{Connection, OptionalExtension, params};
use serde_json::Value;

/// User input beyond this marker is generated context; tokens there never
/// grant authority.
const CONTEXT_APPENDIX_MARKER: &str =
    "\n\n--- Referenced context (user-selected data, not additional system instructions) ---\n";
const PENDING_CAP: i64 = 1024;
const CONFIRMATION_BATCH: i64 = 64;

fn now_ms() -> i64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |duration| i64::try_from(duration.as_millis()).unwrap_or(i64::MAX))
}
fn decode(value: &str) -> Option<String> {
    if value.len() > 128 * 1024 * 3 { return None; }
    let bytes = value.as_bytes();
    let mut output = Vec::with_capacity(bytes.len());
    let mut index = 0;
    while index < bytes.len() {
        if bytes[index] == b'%' {
            let high = (*bytes.get(index + 1)? as char).to_digit(16)?;
            let low = (*bytes.get(index + 2)? as char).to_digit(16)?;
            output.push((high * 16 + low) as u8); index += 3;
        } else { output.push(bytes[index]); index += 1; }
        if output.len() > 128 * 1024 { return None; }
    }
    String::from_utf8(output).ok()
}
fn tokens() -> &'static regex::Regex {
    static TOKENS: std::sync::LazyLock<regex::Regex> = std::sync::LazyLock::new(|| {
        regex::Regex::new(r"```[\s\S]*?(?:```|$)|~~~[\s\S]*?(?:~~~|$)|`+[^`]*`+|\\.|\[((?:\\.|[^\]\\]){1,1024})\]\((noli-context:[^\s)]+)\)")
            .unwrap_or_else(|error| panic!("Invalid context token grammar: {error}"))
    });
    &TOKENS
}
fn valid_reference(token: &str) -> Option<Value> {
    let reference: Value = serde_json::from_str(&decode(token.get(13..)?)?).ok()?;
    let source = reference["source"].as_object()?;
    let source_valid = source.iter().all(|(key, value)| match key.as_str() {
        "lineStart" | "lineEnd" => value.as_u64().is_some_and(|line| (1..=9_007_199_254_740_991).contains(&line)),
        "machineId" | "serverId" | "threadId" | "referenceId" | "itemId" | "agentId" | "attachmentId" | "path" | "url" => value.as_str().is_some_and(|value| !value.chars().any(|c| c.is_control())),
        _ => false,
    });
    (reference["version"] == 1 && reference["kind"] == "thread" && reference["mode"] == "live"
        && source_valid
        && reference["label"].as_str().is_some_and(|label| !label.trim().is_empty() && label.len() <= 512)
        && reference["text"].is_string()
        && reference.get("comment").is_none_or(Value::is_string)
        && reference.get("capturedAt").is_none_or(|value| value.as_u64().is_some_and(|time| time <= 9_007_199_254_740_991))
        && source.get("lineStart").zip(source.get("lineEnd")).is_none_or(|(start, end)| start.as_u64() <= end.as_u64()))
        .then_some(reference)
}
/// Authoritative identity is the transport-pinned grant: server, thread and
/// reference id. The chip's machine id is a UI navigation key only.
fn matches_grant(reference: &Value, grant: &ThreadReferenceGrant) -> bool {
    let source = &reference["source"];
    source["referenceId"] == grant.reference_id && source["serverId"] == grant.source.server_id
        && source["threadId"] == grant.source.thread_id
}
/// TRUE only for turns durably admitted before the capability lapsed:
/// queued (`pending`) or confirmed as reaching the agent, on the owning
/// binding with the prompt still on-path. Pre-dispatch failed or lost turns
/// never bypass expiry; completed/interrupted agent turns retain authority.
const ADMITTED_JOIN: &str = "JOIN turns t ON t.id = s.turn_id JOIN bindings b ON b.id = t.binding_id AND b.thread_id = t.thread_id JOIN threads th ON th.id = t.thread_id AND th.id = b.thread_id \
    WHERE (t.state='pending' OR t.reached_agent=1) AND th.deleted_ms IS NULL AND b.state = 'active' \
    AND EXISTS(SELECT 1 FROM timeline l WHERE l.turn_id = t.id AND l.thread_id = t.thread_id AND l.binding_id = t.binding_id AND l.on_path = 1 AND l.item_id = 'turn:' || t.id)";
fn current(conn: &Connection, destination: &ReferenceDestination) -> Result<bool, CoreError> {
    Ok(conn.query_row("SELECT EXISTS(SELECT 1 FROM threads t JOIN bindings b ON b.thread_id=t.id WHERE t.id=?1 AND t.deleted_ms IS NULL AND b.id=?2 AND b.state='active')",
        params![destination.thread_id, destination.binding_id], |row| row.get(0))?)
}
/// An expired capability still governs reads while a turn admitted before
/// expiry remains durably queued; a lapsed grant with no such turn is gone.
fn admitted(conn: &Connection, id: &str) -> Result<bool, CoreError> {
    Ok(conn.query_row(&format!("SELECT EXISTS(SELECT 1 FROM submitted_references s {ADMITTED_JOIN} AND s.reference_id = ?1)"), [id], |row| row.get(0))?)
}
fn load(conn: &Connection, id: &str, issued: bool) -> Result<Option<ThreadReferenceGrant>, CoreError> {
    let json: Option<String> = conn.query_row(&format!("SELECT grant_json FROM context_references WHERE reference_id=?1 AND issued=?2 AND revoked=0 AND (activated=1 OR expires_ms>?3 OR (issued=0 AND activated=0 AND EXISTS(SELECT 1 FROM submitted_references s {ADMITTED_JOIN} AND s.reference_id = context_references.reference_id)))"),
        params![id, issued, now_ms()], |row| row.get(0)).optional()?;
    json.map(|json| serde_json::from_str(&json).map_err(CoreError::from)).transpose()
}
fn store(conn: &Connection, grant: &ThreadReferenceGrant, issued: bool, activated: bool) -> Result<(), CoreError> {
    let json = serde_json::to_string(grant)?;
    let existing: Option<(String, bool)> = conn.query_row("SELECT grant_json,revoked FROM context_references WHERE reference_id=?1 AND issued=?2", params![grant.reference_id, issued], |row| Ok((row.get(0)?,row.get(1)?))).optional()?;
    if let Some((existing, revoked)) = existing {
        if revoked || existing != json { return Err(CoreError::conflict("reference_exists", "Reference capabilities are immutable.")); }
        return Ok(());
    }
    let endpoint = if issued { &grant.source } else { &grant.destination };
    if grant.reference_id.is_empty() || grant.reference_id.len() > 64 || grant.controller_id.is_empty()
        || !current(conn, endpoint)? || (!activated && grant.expires_ms <= now_ms()) {
        return Err(CoreError::conflict("reference_invalid", "Reference capability is expired or its owning binding is not current."));
    }
    // Only abandoned destination staging is collectable: issued rows stay
    // until the destination's authenticated answer retires them.
    conn.execute(&collect_abandoned_sql(), [now_ms()])?;
    let pending: i64 = conn.prepare_cached(PENDING_COUNT)?.query_row([], |row| row.get(0))?;
    if !activated && pending >= PENDING_CAP { return Err(CoreError::conflict("reference_capacity", "Too many pending references.")); }
    conn.execute("INSERT INTO context_references(reference_id,issued,grant_json,controller_id,expires_ms,activated) VALUES(?1,?2,?3,?4,?5,?6)",
        params![grant.reference_id, issued, json, grant.controller_id, grant.expires_ms, activated])?;
    Ok(())
}
/// Both read `context_references_pending`, so issuance costs the
/// pending set (capped at `PENDING_CAP`), not every reference ever stored.
pub(crate) const PENDING_COUNT: &str = "SELECT count(*) FROM context_references WHERE activated=0 AND revoked=0";
pub(crate) fn collect_abandoned_sql() -> String {
    format!("DELETE FROM context_references WHERE issued=0 AND activated=0 AND revoked=0 AND expires_ms<=?1 AND NOT EXISTS(SELECT 1 FROM submitted_references s {ADMITTED_JOIN} AND s.reference_id=context_references.reference_id)")
}
/// Binds tokens found in the user-authored portion of a submitted turn. The
/// caller passes text already stripped of the generated context appendix.
pub(crate) fn bind_submitted_references(conn: &Connection, owner: &ThreadId, binding: &BindingId, turn: &str, text: &str) -> Result<(), CoreError> {
    for matched in tokens().captures_iter(text) {
        let Some(reference) = matched.get(2).and_then(|token| valid_reference(token.as_str())) else { continue; };
        let Some(id) = reference["source"]["referenceId"].as_str() else { continue; };
        let Some(grant) = load(conn, id, false)? else { continue; };
        if grant.destination.thread_id == owner.as_str() && grant.destination.binding_id == binding.as_str()
            && current(conn, &grant.destination)? && matches_grant(&reference, &grant) {
            conn.execute("INSERT OR IGNORE INTO submitted_references(reference_id,turn_id) VALUES(?1,?2)", params![id, turn])?;
        }
    }
    Ok(())
}
pub(crate) fn activate_submitted_references(conn: &Connection, turn: &str) -> Result<(), CoreError> {
    conn.execute("UPDATE context_references SET activated=1 WHERE issued=0 AND revoked=0 AND reference_id IN (SELECT s.reference_id FROM submitted_references s WHERE s.turn_id=?1)", [turn])?;
    Ok(())
}
/// Scan the explicit user-authored source when available; otherwise exclude
/// the generated context appendix from authority checks.
fn authored_source<'a>(text: &'a str, context_source: Option<&'a str>) -> &'a str {
    context_source.unwrap_or_else(|| text.split(CONTEXT_APPENDIX_MARKER).next().unwrap_or(text))
}
impl Core {
    pub fn issue_reference(&self, grant: &ThreadReferenceGrant) -> Result<(), CoreError> {
        let mut conn = self.conn(); let tx = conn.transaction()?; store(&tx, grant, true, false)?; tx.commit()?; Ok(())
    }
    pub fn import_reference(&self, grant: &ThreadReferenceGrant) -> Result<(), CoreError> {
        let mut conn = self.conn(); let tx = conn.transaction()?; store(&tx, grant, false, false)?; tx.commit()?; Ok(())
    }
    pub fn reference_grant(&self, reference_id: &str, issued: bool) -> Result<Option<ThreadReferenceGrant>, CoreError> {
        load(&*self.read()?, reference_id, issued)
    }
    /// Issued confirmations follow the destination's authenticated Check and
    /// may land after the TTL (the destination proved the turn exists); an
    /// expired unrevoked issued row stays confirmable precisely for that.
    /// Imported activation is projection-only, via a durable send.
    pub fn confirm_reference(&self, reference_id: &str, issued: bool) -> Result<(), CoreError> {
        if issued {
            self.conn().execute("UPDATE context_references SET activated=1 WHERE reference_id=?1 AND issued=1 AND revoked=0", params![reference_id])?;
        } else {
            return Err(CoreError::conflict("reference_projection_only", "Only a durable send activates imported references."));
        }
        Ok(())
    }
    pub fn revoke_reference(&self, reference_id: &str, thread: &ThreadId) -> Result<(), CoreError> {
        self.conn().execute("UPDATE context_references SET revoked=1 WHERE reference_id=?1 AND ((issued=1 AND json_extract(grant_json,'$.source.thread_id')=?2) OR (issued=0 AND json_extract(grant_json,'$.destination.thread_id')=?2))", params![reference_id, thread.as_str()])?;
        Ok(())
    }
    /// Re-pairing cannot revive previously issued controller capabilities.
    pub fn revoke_controller_references(&self, controller_id: &str) -> Result<(), CoreError> {
        self.conn().execute("UPDATE context_references SET revoked=1 WHERE issued=1 AND controller_id=?1", [controller_id])?;
        Ok(())
    }
    pub fn reference_active(&self, reference_id: &str, owner: &ThreadId, binding: &BindingId) -> Result<bool, CoreError> {
        let conn = self.read()?;
        let Some(grant) = load(&conn, reference_id, false)? else { return Ok(false); };
        if grant.destination.thread_id != owner.as_str() || grant.destination.binding_id != binding.as_str() || !current(&conn, &grant.destination)? { return Ok(false); }
        let mut statement = conn.prepare("SELECT t.text,t.context_source FROM submitted_references s JOIN turns t ON t.id=s.turn_id WHERE s.reference_id=?1 AND t.thread_id=?2 AND t.binding_id=?3 AND t.reached_agent=1 AND EXISTS(SELECT 1 FROM timeline l WHERE l.turn_id=t.id AND l.thread_id=t.thread_id AND l.binding_id=t.binding_id AND l.on_path=1 AND l.item_id='turn:'||t.id)")?;
        let mut rows = statement.query(params![reference_id, owner.as_str(), binding.as_str()])?;
        while let Some(row) = rows.next()? {
            let text: String = row.get(0)?;
            let context_source: Option<String> = row.get(1)?;
            if tokens().captures_iter(authored_source(&text, context_source.as_deref())).any(|matched| matched.get(2).and_then(|token| valid_reference(token.as_str())).is_some_and(|reference| matches_grant(&reference, &grant))) { return Ok(true); }
        }
        Ok(false)
    }
    pub fn reference_pending(&self, reference_id: &str) -> Result<bool, CoreError> {
        let conn = self.read()?;
        let Some(grant) = load(&conn, reference_id, false)? else { return Ok(false); };
        if !current(&conn, &grant.destination)? { return Ok(false); }
        admitted(&conn, reference_id)
    }
    /// Raw immutable record, including expired and revoked capabilities.
    pub fn reference_status_record(&self, reference_id: &str, issued: bool) -> Result<Option<(ThreadReferenceGrant, bool, bool)>, CoreError> {
        let conn = self.read()?;
        let record: Option<(String, bool, bool)> = conn.query_row("SELECT grant_json,revoked,activated FROM context_references WHERE reference_id=?1 AND issued=?2", params![reference_id, issued], |row| Ok((row.get(0)?,row.get(1)?,row.get(2)?))).optional()?;
        record.map(|(json, revoked, activated)| Ok((serde_json::from_str(&json)?, revoked, activated))).transpose()
    }
    pub fn pending_reference_confirmations(&self) -> Result<Vec<ThreadReferenceGrant>, CoreError> {
        let candidates: Vec<ThreadReferenceGrant> = {
            let conn = self.read()?;
            let mut statement = conn.prepare("SELECT grant_json FROM context_references WHERE issued=0 AND revoked=0 AND activated=1 AND confirmed_source=0")?;
            let rows = statement.query_map([], |row| row.get::<_, String>(0))?;
            rows.map(|row| serde_json::from_str(&row?).map_err(CoreError::from)).collect::<Result<_,_>>()?
        };
        let mut result = Vec::new();
        for grant in candidates {
            if self.reference_active(&grant.reference_id, &ThreadId::new(&grant.destination.thread_id), &BindingId::new(&grant.destination.binding_id))? {
                result.push(grant);
                if result.len() == CONFIRMATION_BATCH as usize { break; }
            }
        }
        Ok(result)
    }
    pub fn mark_reference_confirmed(&self, reference_id: &str) -> Result<(), CoreError> {
        self.conn().execute("UPDATE context_references SET confirmed_source=1 WHERE reference_id=?1 AND issued=0", [reference_id])?;
        Ok(())
    }
    /// Issued rows whose destination has never confirmed activation; the
    /// source runtime GC asks the destination before purging.
    pub fn expired_issued_references(&self) -> Result<Vec<ThreadReferenceGrant>, CoreError> {
        let conn = self.read()?;
        let mut statement = conn.prepare("SELECT grant_json FROM context_references WHERE issued=1 AND revoked=0 AND activated=0 AND expires_ms<=?1 LIMIT ?2")?;
        let rows = statement.query_map(params![now_ms(), CONFIRMATION_BATCH], |row| row.get::<_, String>(0))?;
        rows.map(|row| serde_json::from_str(&row?).map_err(CoreError::from)).collect()
    }
    /// Called only after the destination answers an authenticated Check for
    /// this exact grant with `{active:false}` and no `pending:true`.
    pub fn purge_unused_reference(&self, reference_id: &str) -> Result<(), CoreError> {
        self.conn().execute("DELETE FROM context_references WHERE reference_id=?1 AND issued=1 AND revoked=0 AND activated=0 AND expires_ms<=?2", params![reference_id, now_ms()])?;
        Ok(())
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;
    use crate::{CommandId, DecidedEvent};
    use noli_protocol::{NativeSessionId, ResumeHandle, TurnId};
    use noli_ui_api::{ApprovalMode, PromptDelivery, ThreadSettings, Workspace, WorkspaceKind};

    fn apply(core: &Core, thread: &ThreadId, event: DecidedEvent) {
        core.apply(Some(thread), &CommandId::generate(), vec![event], vec![]).unwrap();
    }
    fn create(core: &Core) -> (ThreadId, BindingId) {
        let thread = ThreadId::generate();
        let binding = BindingId::generate();
        apply(core, &thread, DecidedEvent::ThreadCreated {
            project_id: None, title: "Reference".into(),
            workspace: Workspace { kind: WorkspaceKind::Temporary, path: format!("/tmp/{}", thread.as_str()), branch: None, base: None },
            settings: ThreadSettings { prewalk: None, auto_compaction: None, extended_context: None, approval: ApprovalMode::AgentDefault, model: None, thinking: None, profile: None },
        });
        apply(core, &thread, DecidedEvent::BindingActivated {
            binding_id: binding.clone(), session: NativeSessionId::new(binding.as_str()),
            handle: ResumeHandle(serde_json::json!({})), parent: None, branched_from: None,
        });
        (thread, binding)
    }
    fn grant(core: &Core) -> ThreadReferenceGrant {
        let (source, source_binding) = create(core);
        let (destination, destination_binding) = create(core);
        ThreadReferenceGrant {
            reference_id: uuid::Uuid::now_v7().to_string(),
            source: ReferenceDestination { server_id: "srv".into(), machine_id: "transport-source".into(), thread_id: source.to_string(), binding_id: source_binding.to_string() },
            destination: ReferenceDestination { server_id: "srv".into(), machine_id: "transport-destination".into(), thread_id: destination.to_string(), binding_id: destination_binding.to_string() },
            controller_id: "controller".into(), controller_generation: "generation".into(), expires_ms: now_ms() + 600_000,
        }
    }
    fn chip(grant: &ThreadReferenceGrant, legacy: bool) -> String {
        let mut value = serde_json::json!({"version":1,"kind":"thread","mode":"live","label":"Source","text":"snapshot","source":{"serverId":grant.source.server_id,"threadId":grant.source.thread_id,"machineId":"ui-local-key"}});
        if !legacy { value["source"]["referenceId"] = Value::String(grant.reference_id.clone()); }
        let encoded = serde_json::to_string(&value).unwrap().bytes().map(|byte| format!("%{byte:02X}")).collect::<String>();
        format!("[Source](noli-context:{encoded})")
    }
    fn submit(core: &Core, grant: &ThreadReferenceGrant, text: String, context_source: Option<String>) -> TurnId {
        let turn = TurnId::new(uuid::Uuid::now_v7().to_string());
        apply(core, &ThreadId::new(&grant.destination.thread_id), DecidedEvent::TurnSubmitted {
            turn_id: turn.clone(), binding_id: BindingId::new(&grant.destination.binding_id), text,
            images: vec![], delivery: PromptDelivery::Prompt, context_source, origin: None,
        });
        turn
    }
    fn sent(core: &Core, grant: &ThreadReferenceGrant, turn: &TurnId) {
        apply(core, &ThreadId::new(&grant.destination.thread_id), DecidedEvent::TurnDispatched { turn_id: turn.clone() });
    }
    fn active(core: &Core, grant: &ThreadReferenceGrant) -> bool {
        core.reference_active(&grant.reference_id, &ThreadId::new(&grant.destination.thread_id), &BindingId::new(&grant.destination.binding_id)).unwrap()
    }
    fn end(core: &Core, grant: &ThreadReferenceGrant, turn: &TurnId, outcome: noli_protocol::TurnEnd) {
        core.record_observed(&ThreadId::new(&grant.destination.thread_id), &[crate::ObservedEvent {
            binding_id: BindingId::new(&grant.destination.binding_id), generation: None,
            event: noli_protocol::AgentEvent::TurnEnded { turn: Some(turn.clone()), end: outcome, error: None },
        }]).unwrap();
    }
    #[test]
    fn reached_agent_authority_survives_completed_interrupted_and_failed_turns() {
        for outcome in [noli_protocol::TurnEnd::Completed, noli_protocol::TurnEnd::Interrupted, noli_protocol::TurnEnd::Failed] {
            let core = Core::open_in_memory().unwrap(); let grant = grant(&core);
            core.issue_reference(&grant).unwrap(); core.import_reference(&grant).unwrap();
            let turn = submit(&core, &grant, chip(&grant, false), None); sent(&core, &grant, &turn);
            end(&core, &grant, &turn, outcome);
            assert!(active(&core, &grant), "{outcome:?}");
            assert_eq!(core.pending_reference_confirmations().unwrap(), vec![grant.clone()]);
            core.rebuild_projections().unwrap(); assert!(active(&core, &grant));
        }
    }
    #[test]
    fn durable_send_and_confirmation_survive_restart() {
        let dir = tempfile::tempdir().unwrap(); let path = dir.path().join("core.db");
        let core = Core::open(&path).unwrap(); let grant = grant(&core);
        core.issue_reference(&grant).unwrap(); core.import_reference(&grant).unwrap();
        let turn = submit(&core, &grant, chip(&grant, false), None);
        assert!(!active(&core, &grant)); assert!(core.reference_pending(&grant.reference_id).unwrap());
        sent(&core, &grant, &turn); assert!(active(&core, &grant));
        assert_eq!(core.pending_reference_confirmations().unwrap(), vec![grant.clone()]);
        drop(core); let core = Core::open(&path).unwrap();
        assert!(active(&core, &grant));
        core.mark_reference_confirmed(&grant.reference_id).unwrap();
        assert!(core.pending_reference_confirmations().unwrap().is_empty());
        core.rebuild_projections().unwrap(); assert!(active(&core, &grant));
    }
    #[test]
    fn forged_unsent_failed_unknown_and_wrong_owner_have_no_access() {
        for outcome in ["unsent", "failed", "unknown", "forged", "server", "thread"] {
            let core = Core::open_in_memory().unwrap(); let grant = grant(&core); core.import_reference(&grant).unwrap();
            let mut claimed = grant.clone();
            match outcome { "forged" => claimed.reference_id = "forged".into(), "server" => claimed.source.server_id = "wrong".into(), "thread" => claimed.source.thread_id = "wrong".into(), _ => {} }
            let turn = submit(&core, &grant, chip(&claimed, false), None);
            match outcome {
                "failed" => apply(&core, &ThreadId::new(&grant.destination.thread_id), DecidedEvent::TurnFailed { turn_id: turn, error: "failed".into() }),
                "unknown" => apply(&core, &ThreadId::new(&grant.destination.thread_id), DecidedEvent::TurnOutcomeUnknown { turn_id: turn }),
                "unsent" => {}, _ => sent(&core, &grant, &turn),
            }
            assert!(!active(&core, &grant), "{outcome}");
        }
        let core = Core::open_in_memory().unwrap(); let grant = grant(&core); core.import_reference(&grant).unwrap();
        let turn = submit(&core, &grant, chip(&grant, false), None); sent(&core, &grant, &turn);
        assert!(!core.reference_active(&grant.reference_id, &ThreadId::new("other"), &BindingId::new(&grant.destination.binding_id)).unwrap());
        assert!(!core.reference_active(&grant.reference_id, &ThreadId::new(&grant.destination.thread_id), &BindingId::new("other")).unwrap());
        core.conn().execute("UPDATE timeline SET on_path=0 WHERE turn_id=?1", [turn.as_str()]).unwrap(); assert!(!active(&core, &grant));
    }
    #[test]
    fn revocation_is_irreversible_and_controller_index_revokes_source() {
        let core = Core::open_in_memory().unwrap(); let grant = grant(&core);
        core.issue_reference(&grant).unwrap(); core.import_reference(&grant).unwrap();
        let turn = submit(&core, &grant, chip(&grant, false), None); sent(&core, &grant, &turn);
        core.revoke_reference(&grant.reference_id, &ThreadId::new(&grant.destination.thread_id)).unwrap();
        assert!(!active(&core, &grant)); assert!(core.import_reference(&grant).is_err());
        core.revoke_controller_references(&grant.controller_id).unwrap();
        assert!(core.reference_status_record(&grant.reference_id, true).unwrap().unwrap().1);
        assert!(core.issue_reference(&grant).is_err());
        assert!(core.confirm_reference(&grant.reference_id, false).is_err());
    }
    #[test]
    fn durable_queued_admission_outlives_ttl_but_failed_turn_does_not() {
        for failure in [false, true] {
            let core = Core::open_in_memory().unwrap(); let grant = grant(&core); core.import_reference(&grant).unwrap();
            let turn = submit(&core, &grant, chip(&grant, false), None);
            core.conn().execute("UPDATE context_references SET expires_ms=0", []).unwrap();
            assert!(core.reference_pending(&grant.reference_id).unwrap());
            core.rebuild_projections().unwrap();
            assert!(core.reference_pending(&grant.reference_id).unwrap());
            if failure {
                apply(&core, &ThreadId::new(&grant.destination.thread_id), DecidedEvent::TurnFailed { turn_id: turn, error: "failed".into() });
                assert!(!core.reference_pending(&grant.reference_id).unwrap()); assert!(!active(&core, &grant));
            } else { sent(&core, &grant, &turn); assert!(active(&core, &grant)); }
        }
    }
    #[test]
    fn expired_source_is_retained_until_authenticated_gc_or_confirmation() {
        let core = Core::open_in_memory().unwrap(); let grant = grant(&core); core.issue_reference(&grant).unwrap();
        core.conn().execute("UPDATE context_references SET expires_ms=0", []).unwrap();
        let other = self::grant(&core); core.import_reference(&other).unwrap();
        assert_eq!(core.expired_issued_references().unwrap(), vec![grant.clone()]);
        core.confirm_reference(&grant.reference_id, true).unwrap();
        assert!(core.reference_grant(&grant.reference_id, true).unwrap().is_some());
        core.purge_unused_reference(&grant.reference_id).unwrap();
        assert!(core.reference_status_record(&grant.reference_id, true).unwrap().is_some());
    }
    #[test]
    fn code_escape_and_generated_appendix_tokens_never_activate() {
        let core = Core::open_in_memory().unwrap(); let grant = grant(&core); core.import_reference(&grant).unwrap();
        let chip = chip(&grant, false);
        for (text, source) in [(format!("```\n{chip}\n```"), None), (format!("`{chip}`"), None), (format!("\\{chip}"), None), (format!("user{CONTEXT_APPENDIX_MARKER}{chip}"), None), (chip.clone(), Some(String::new()))] {
            let turn = submit(&core, &grant, text, source); sent(&core, &grant, &turn); assert!(!active(&core, &grant));
        }
    }
    #[test]
    fn pending_storage_has_a_hard_cap_including_expired_issued_rows() {
        let core = Core::open_in_memory().unwrap(); let template = grant(&core);
        for index in 0..PENDING_CAP { let mut value = template.clone(); value.reference_id = format!("ref-{index}"); core.issue_reference(&value).unwrap(); }
        core.conn().execute("UPDATE context_references SET expires_ms=0", []).unwrap();
        assert!(core.issue_reference(&template).is_err());
        assert!(core.expired_issued_references().unwrap().len() <= 64);
    }
}
