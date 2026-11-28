//! Binding-scoped native child snapshots, deliberately independent of replay.

use std::collections::HashSet;

use noli_protocol::{AgentOutput, AgentOutputSpan, AgentsListResult};
use rusqlite::{Connection, OptionalExtension, TransactionBehavior, params};

use crate::{BindingId, Core, CoreError, ThreadId, projection::require_binding_of};

const MAX_PAGE_LINES: u32 = 500;
const MAX_PAGE_BYTES: usize = 64 * 1024;
const MAX_SAFE_OFFSET: u64 = 9_007_199_254_740_991;

impl Core {
    /// Commits a native roster observation for the current binding. Returns
    /// whether its semantic data changed; no native event or journal is added.
    pub fn save_child_roster(
        &self,
        thread: &ThreadId,
        binding: &BindingId,
        roster: &AgentsListResult,
    ) -> Result<bool, CoreError> {
        let mut ids = HashSet::with_capacity(roster.agents.len());
        for agent in &roster.agents {
            require_agent_id(&agent.id)?;
            if !ids.insert(agent.id.as_str()) {
                return Err(invalid("Child roster contains duplicate identities"));
            }
            if !agent.cost.is_finite()
                || agent.session_cost.is_some_and(|cost| !cost.is_finite())
                || agent.tokens_per_second.is_some_and(|rate| !rate.is_finite())
            {
                return Err(invalid("Child roster contains non-finite metrics"));
            }
        }
        let mut conn = self.conn();
        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
        require_current_binding(&tx, thread, binding)?;
        let previous: Option<String> = tx.query_row(
            "SELECT roster FROM child_rosters WHERE thread_id = ?1 AND binding_id = ?2",
            params![thread.as_str(), binding.as_str()],
            |row| row.get(0),
        ).optional()?;
        if let Some(previous) = previous
            && serde_json::from_str::<AgentsListResult>(&previous)? == *roster
        {
            return Ok(false);
        }
        tx.execute(
            "INSERT INTO child_rosters (thread_id, binding_id, roster) VALUES (?1, ?2, ?3)
             ON CONFLICT (thread_id, binding_id) DO UPDATE SET roster = excluded.roster",
            params![thread.as_str(), binding.as_str(), serde_json::to_string(roster)?],
        )?;
        tx.commit()?;
        Ok(true)
    }

    /// Reads a stored roster without contacting the native process. Historical
    /// owned bindings and stopped/archived parents remain readable.
    pub fn child_roster(
        &self,
        thread: &ThreadId,
        binding: &BindingId,
    ) -> Result<Option<AgentsListResult>, CoreError> {
        let conn = self.read()?;
        require_binding_of(&conn, thread, binding)?;
        let stored: Option<String> = conn.query_row(
            "SELECT roster FROM child_rosters WHERE thread_id = ?1 AND binding_id = ?2",
            params![thread.as_str(), binding.as_str()],
            |row| row.get(0),
        ).optional()?;
        stored.map(|stored| serde_json::from_str(&stored).map_err(CoreError::from)).transpose()
    }

    /// Atomically replaces a child's complete history. `pages` must be oldest
    /// first, beginning at `next_offset == None`, with a contiguous line cursor
    /// chain through the newest page. Split native spans are reunited before
    /// comparison, so changing native page boundaries alone is not a change.
    /// `revision` is the bridge's whole-transcript identity every page shared,
    /// or `None` when the bridge reported none. Returns whether the history
    /// changed; a new revision of identical content is recorded without one.
    pub fn save_child_history(
        &self,
        thread: &ThreadId,
        binding: &BindingId,
        agent_id: &str,
        pages: &[AgentOutput],
        revision: Option<&str>,
    ) -> Result<bool, CoreError> {
        require_agent_id(agent_id)?;
        let output = normalize(agent_id, pages)?;
        let mut conn = self.conn();
        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
        require_current_binding(&tx, thread, binding)?;
        let previous: Option<(String, Option<String>)> = tx.query_row(
            "SELECT output, revision FROM child_histories WHERE thread_id = ?1 AND binding_id = ?2 AND agent_id = ?3",
            params![thread.as_str(), binding.as_str(), agent_id],
            |row| Ok((row.get(0)?, row.get(1)?)),
        ).optional()?;
        if let Some((previous, previous_revision)) = previous
            && serde_json::from_str::<AgentOutput>(&previous)? == output
        {
            if previous_revision.as_deref() != revision {
                tx.execute(
                    "UPDATE child_histories SET revision = ?4 WHERE thread_id = ?1 AND binding_id = ?2 AND agent_id = ?3",
                    params![thread.as_str(), binding.as_str(), agent_id, revision],
                )?;
                tx.commit()?;
            }
            return Ok(false);
        }
        tx.execute(
            "INSERT INTO child_histories (thread_id, binding_id, agent_id, output, revision) VALUES (?1, ?2, ?3, ?4, ?5)
             ON CONFLICT (thread_id, binding_id, agent_id) DO UPDATE SET output = excluded.output, revision = excluded.revision",
            params![thread.as_str(), binding.as_str(), agent_id, serde_json::to_string(&output)?, revision],
        )?;
        tx.commit()?;
        Ok(true)
    }

    /// The bridge revision of a child's stored snapshot, without decoding it.
    /// `None` when there is no snapshot or its bridge reported no revision.
    pub fn child_revision(
        &self,
        thread: &ThreadId,
        binding: &BindingId,
        agent_id: &str,
    ) -> Result<Option<String>, CoreError> {
        require_agent_id(agent_id)?;
        let conn = self.read()?;
        require_binding_of(&conn, thread, binding)?;
        Ok(conn.query_row(
            "SELECT revision FROM child_histories WHERE thread_id = ?1 AND binding_id = ?2 AND agent_id = ?3",
            params![thread.as_str(), binding.as_str(), agent_id],
            |row| row.get::<_, Option<String>>(0),
        ).optional()?.flatten())
    }

    /// Reads a bounded stored transcript page, oldest to newest within the
    /// page. `offset` is an exclusive upper line index (`None` means newest).
    /// `next_offset` walks toward older pages and is `None` at line zero.
    /// Limits match the native endpoint (1..=500 lines, <=64 KiB of text).
    pub fn child_output(
        &self,
        thread: &ThreadId,
        binding: &BindingId,
        agent_id: &str,
        offset: Option<u64>,
        limit: u32,
    ) -> Result<Option<AgentOutput>, CoreError> {
        require_agent_id(agent_id)?;
        if limit == 0 || limit > MAX_PAGE_LINES || offset.is_some_and(|n| n > MAX_SAFE_OFFSET) {
            return Err(invalid("Invalid child transcript page bounds"));
        }
        let stored: Option<String> = {
            let conn = self.read()?;
            require_binding_of(&conn, thread, binding)?;
            conn.query_row(
                "SELECT output FROM child_histories WHERE thread_id = ?1 AND binding_id = ?2 AND agent_id = ?3",
                params![thread.as_str(), binding.as_str(), agent_id],
                |row| row.get(0),
            ).optional()?
        };
        stored.map(|stored| {
            let output: AgentOutput = serde_json::from_str(&stored)?;
            paginate(output, offset, limit)
        }).transpose()
    }
}

fn invalid(message: &str) -> CoreError {
    CoreError::InvalidInput(message.into())
}

fn require_agent_id(agent_id: &str) -> Result<(), CoreError> {
    if agent_id.is_empty() || agent_id.len() > 512 {
        return Err(invalid("Invalid child identity"));
    }
    Ok(())
}

fn require_current_binding(
    conn: &Connection,
    thread: &ThreadId,
    binding: &BindingId,
) -> Result<(), CoreError> {
    require_binding_of(conn, thread, binding)?;
    // Identical to the current-binding selection used by thread summaries;
    // a lost current binding may still receive the final pre-Stop snapshot.
    let current: Option<String> = conn.query_row(
        crate::store::CURRENT_BINDING,
        [thread.as_str()],
        |row| row.get(0),
    )?;
    if current.as_deref() != Some(binding.as_str()) {
        return Err(CoreError::conflict(
            "child_binding_stale",
            "The child snapshot belongs to a conversation that is no longer current.",
        ));
    }
    Ok(())
}

fn same_span(left: &AgentOutputSpan, right: &AgentOutputSpan) -> bool {
    left.id == right.id && left.role == right.role && left.tool == right.tool
        && left.created_ms == right.created_ms
}

fn validate_page(page: &AgentOutput) -> Result<u32, CoreError> {
    if page.text.len() > MAX_PAGE_BYTES
        || page.text.split('\n').count() > MAX_PAGE_LINES as usize
        || page.spans.len() > MAX_PAGE_LINES as usize
        || page.spans.iter().any(|span| span.start > span.end)
        || page.spans.windows(2).any(|pair| pair[0].end > pair[1].start)
    {
        return Err(invalid("Invalid child transcript page"));
    }
    // Check all endpoints in one scalar scan, including surrogate boundaries.
    let mut endpoints = page.spans.iter().flat_map(|span| [span.start, span.end]).peekable();
    let mut units = 0_u32;
    for ch in page.text.chars() {
        while endpoints.peek() == Some(&units) {
            endpoints.next();
        }
        units += ch.len_utf16() as u32;
        if endpoints.peek().is_some_and(|endpoint| *endpoint < units) {
            return Err(invalid("Child span splits a UTF-16 scalar"));
        }
    }
    while endpoints.peek() == Some(&units) {
        endpoints.next();
    }
    if endpoints.next().is_some() {
        return Err(invalid("Child span exceeds its transcript page"));
    }
    Ok(units)
}

fn normalize(agent_id: &str, pages: &[AgentOutput]) -> Result<AgentOutput, CoreError> {
    if pages.is_empty() || pages[0].next_offset.is_some() {
        return Err(invalid("Child history must include its oldest page"));
    }
    let text_capacity = pages.iter().try_fold(pages.len() - 1, |size, page| {
        size.checked_add(page.text.len()).ok_or_else(|| invalid("Child history exceeds storage bounds"))
    })?;
    let span_capacity = pages.iter().try_fold(0_usize, |size, page| {
        size.checked_add(page.spans.len()).ok_or_else(|| invalid("Child history exceeds storage bounds"))
    })?;
    let mut output = AgentOutput {
        agent_id: agent_id.into(), text: String::with_capacity(text_capacity),
        spans: Vec::with_capacity(span_capacity), next_offset: None,
    };
    let mut units = 0_u32;
    let mut lines = 0_u64;
    let mut continues_at_boundary = false;
    for (index, page) in pages.iter().enumerate() {
        if page.agent_id != agent_id
            || (index > 0 && page.next_offset != Some(lines))
        {
            return Err(invalid("Child history pages have mismatched identities or line cursors"));
        }
        let page_units = validate_page(page)?;
        if index > 0 {
            output.text.push('\n');
            units = units.checked_add(1).ok_or_else(|| invalid("Child history exceeds UTF-16 bounds"))?;
        }
        let end = units.checked_add(page_units).ok_or_else(|| invalid("Child history exceeds UTF-16 bounds"))?;
        output.text.push_str(&page.text);
        for (span_index, span) in page.spans.iter().enumerate() {
            let mut span = span.clone();
            span.start += units;
            span.end += units;
            if let Some(previous) = output.spans.last_mut()
                && same_span(previous, &span)
                && (previous.end == span.start
                    || (index > 0 && span_index == 0 && continues_at_boundary && span.start == units))
            {
                previous.end = span.end;
            } else {
                output.spans.push(span);
            }
        }
        if !page.text.is_empty() {
            continues_at_boundary = output.spans.last().is_some_and(|span| span.end == end);
        }
        units = end;
        lines += page.text.split('\n').count() as u64;
    }
    Ok(output)
}


fn paginate(mut output: AgentOutput, offset: Option<u64>, limit: u32) -> Result<AgentOutput, CoreError> {
    if output.text.is_empty() {
        return Ok(output);
    }
    // Store byte and UTF-16 line starts together; slicing never round-trips
    // through UTF-16, so astral characters and CRLF are retained exactly.
    let mut starts = vec![(0_usize, 0_u32)];
    let mut units = 0_u32;
    for (byte, ch) in output.text.char_indices() {
        units += ch.len_utf16() as u32;
        if ch == '\n' {
            starts.push((byte + 1, units));
        }
    }
    let total = starts.len();
    let end = offset.map_or(total, |n| n.min(total as u64) as usize);
    let mut begin = end.saturating_sub(limit as usize);
    let (end_byte, end_units) = if end == total {
        (output.text.len(), units)
    } else if end == 0 {
        (0, 0)
    } else {
        (starts[end].0 - 1, starts[end].1 - 1)
    };
    let span_end = output.spans.partition_point(|span| span.start < end_units);
    let mut span_begin = output.spans[..span_end].partition_point(|span| span.end <= starts[begin].1);
    while end_byte - starts[begin].0 > MAX_PAGE_BYTES
        || span_end - span_begin > MAX_PAGE_LINES as usize
    {
        begin += 1;
        if begin == end {
            return Err(CoreError::Corrupt("Child transcript line exceeds page bounds".into()));
        }
        while span_begin < span_end && output.spans[span_begin].end <= starts[begin].1 {
            span_begin += 1;
        }
    }
    let (begin_byte, begin_units) = if begin == total { (output.text.len(), units) } else { starts[begin] };
    output.spans.retain_mut(|span| {
        if span.end <= begin_units || span.start >= end_units {
            return false;
        }
        span.start = span.start.max(begin_units) - begin_units;
        span.end = span.end.min(end_units) - begin_units;
        true
    });
    output.text.truncate(end_byte);
    drop(output.text.drain(..begin_byte));
    output.next_offset = (begin > 0).then_some(begin as u64);
    Ok(output)
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;
    use crate::DecidedEvent;
    use noli_protocol::{NativeSessionId, ResumeHandle};
    use noli_ui_api::{ApprovalMode, ThreadSettings, Workspace, WorkspaceKind};

    fn create_thread(core: &Core, name: &str) -> ThreadId {
        let thread = ThreadId::new(name);
        core.decide(&thread, &[DecidedEvent::ThreadCreated {
            project_id: None,
            title: name.into(),
            workspace: Workspace {
                kind: WorkspaceKind::Temporary,
                path: format!("/tmp/{name}"),
                branch: None,
                base: None,
            },
            settings: ThreadSettings { prewalk: None, auto_compaction: None, extended_context: None, approval: ApprovalMode::AgentDefault, model: None,
            thinking: None,
            profile: None, },
        }]).unwrap();
        thread
    }

    fn activate(core: &Core, thread: &ThreadId, name: &str) -> BindingId {
        let binding = BindingId::new(name);
        core.decide(thread, &[DecidedEvent::BindingActivated {
            binding_id: binding.clone(),
            session: NativeSessionId::new(format!("session-{name}")),
            handle: ResumeHandle(serde_json::json!({})),
            parent: None,
            branched_from: None,
        }]).unwrap();
        binding
    }

    fn setup() -> (Core, ThreadId, BindingId) {
        let core = Core::open_in_memory().unwrap();
        let thread = create_thread(&core, "thread");
        let binding = activate(&core, &thread, "binding");
        (core, thread, binding)
    }

    fn roster() -> AgentsListResult {
        serde_json::from_value(serde_json::json!({
            "agents": [{"id":"child", "agent":"worker", "description":null,
                "status":"running", "task":"Assignment", "current_tool":null,
                "last_intent":null, "tool_count":1, "tokens":2, "cost":0.1,
                "duration_ms":3}],
            "capabilities": {},
            "discovery": {"status":"complete", "reason":null, "detail":"",
                "restored":[], "pending":[]},
            "definitions": []
        })).unwrap()
    }

    fn page(text: &str, next_offset: Option<u64>) -> AgentOutput {
        AgentOutput {
            agent_id: "child".into(),
            text: text.into(),
            spans: vec![AgentOutputSpan {
                id: "native-message".into(),
                role: "assistant".into(),
                tool: None,
                created_ms: 42,
                start: 0,
                end: text.encode_utf16().count() as u32,
            }],
            next_offset,
        }
    }

    #[test]
    fn snapshots_survive_reopen_and_ignore_native_page_boundaries() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("children.db");
        let core = Core::open(&path).unwrap();
        let thread = create_thread(&core, "thread");
        let binding = activate(&core, &thread, "binding");
        let roster = roster();
        assert!(core.save_child_roster(&thread, &binding, &roster).unwrap());
        assert!(!core.save_child_roster(&thread, &binding, &roster).unwrap());
        let pages = [page("First 😀", None), page("Second", Some(1))];
        assert!(core.save_child_history(&thread, &binding, "child", &pages, Some("r1")).unwrap());
        assert_eq!(core.child_revision(&thread, &binding, "child").unwrap().as_deref(), Some("r1"));
        // Identical content and revision: no change and no row write.
        let writes = core.conn().total_changes();
        assert!(!core.save_child_history(&thread, &binding, "child",
            &[page("First 😀\nSecond", None)], Some("r1")).unwrap());
        assert_eq!(core.conn().total_changes(), writes);
        // A new revision of identical content is recorded, without a change.
        assert!(!core.save_child_history(&thread, &binding, "child",
            &[page("First 😀\nSecond", None)], Some("r2")).unwrap());
        drop(core);
        let core = Core::open(&path).unwrap();
        assert_eq!(core.child_roster(&thread, &binding).unwrap(), Some(roster));
        assert_eq!(core.child_output(&thread, &binding, "child", None, 500).unwrap(),
            Some(page("First 😀\nSecond", None)));
        assert_eq!(core.child_revision(&thread, &binding, "child").unwrap().as_deref(), Some("r2"));
        assert!(core.child_output(&thread, &binding, "missing", None, 500).unwrap().is_none());
        assert_eq!(core.child_revision(&thread, &binding, "missing").unwrap(), None);
        // A snapshot from a bridge without revisions clears the stored one.
        assert!(core.save_child_history(&thread, &binding, "child",
            &[page("First 😀\nSecond\nFinal", None)], None).unwrap());
        assert_eq!(core.child_revision(&thread, &binding, "child").unwrap(), None);
    }

    #[test]
    fn unicode_crlf_and_trailing_empty_line_paginate_without_loss() {
        let (core, thread, binding) = setup();
        let whole = page("α😀\r\nsecond\n終\n", None);
        core.save_child_history(&thread, &binding, "child", &[whole.clone()], None).unwrap();
        let newest = core.child_output(&thread, &binding, "child", None, 2).unwrap().unwrap();
        assert_eq!(newest, page("終\n", Some(2)));
        let oldest = core.child_output(&thread, &binding, "child", newest.next_offset, 2).unwrap().unwrap();
        assert_eq!(oldest, page("α😀\r\nsecond", None));
        assert_eq!(format!("{}\n{}", oldest.text, newest.text), whole.text);
        let empty = core.child_output(&thread, &binding, "child", Some(0), 1).unwrap().unwrap();
        assert_eq!(empty.text, "");
        assert!(empty.spans.is_empty());
        assert_eq!(empty.next_offset, None);
        assert_eq!(core.child_output(&thread, &binding, "child", Some(999), 2).unwrap(), Some(newest));
    }

    #[test]
    fn span_metadata_and_distinct_fragments_are_preserved() {
        let (core, thread, binding) = setup();
        let first = page("😀", None);
        let mut second = page("result\nnext", Some(1));
        second.spans[0].end = 6;
        second.spans.push(AgentOutputSpan {
            id: "native-message".into(), role: "toolResult".into(),
            tool: Some("read".into()), created_ms: 43, start: 7, end: 11,
        });
        core.save_child_history(&thread, &binding, "child", &[first, second], None).unwrap();
        let full = core.child_output(&thread, &binding, "child", None, 500).unwrap().unwrap();
        assert_eq!(full.text, "😀\nresult\nnext");
        assert_eq!(full.spans.len(), 2);
        assert_eq!((full.spans[0].start, full.spans[0].end), (0, 9));
        assert_eq!((full.spans[1].start, full.spans[1].end), (10, 14));
        assert_eq!(full.spans[1].tool.as_deref(), Some("read"));
        let newest = core.child_output(&thread, &binding, "child", None, 1).unwrap().unwrap();
        assert_eq!(newest.text, "next");
        assert_eq!(newest.spans.len(), 1);
        assert_eq!((newest.spans[0].start, newest.spans[0].end), (0, 4));
        assert_eq!(newest.spans[0].created_ms, 43);
    }

    #[test]
    fn binding_isolation_stale_writes_and_stopped_archived_reads() {
        let (core, thread, first) = setup();
        let roster = roster();
        core.save_child_roster(&thread, &first, &roster).unwrap();
        core.save_child_history(&thread, &first, "child", &[page("Original", None)], None).unwrap();
        let second = activate(&core, &thread, "new-binding");
        assert!(core.child_roster(&thread, &second).unwrap().is_none());
        assert!(core.child_output(&thread, &second, "child", None, 1).unwrap().is_none());
        assert_eq!(core.save_child_roster(&thread, &first, &roster).unwrap_err().code(), "child_binding_stale");
        assert_eq!(core.save_child_history(&thread, &first, "child", &[page("Stale", None)], None)
            .unwrap_err().code(), "child_binding_stale");
        core.save_child_history(&thread, &second, "child", &[page("New", None)], None).unwrap();
        let other = create_thread(&core, "other");
        assert!(core.child_output(&other, &first, "child", None, 1).is_err());
        assert!(core.save_child_roster(&other, &first, &roster).is_err());
        core.decide(&thread, &[DecidedEvent::BindingLost {
            binding_id: second.clone(), detail: Some("Stopped".into()),
        }]).unwrap();
        core.decide(&thread, &[DecidedEvent::ThreadArchived]).unwrap();
        assert_eq!(core.child_roster(&thread, &first).unwrap(), Some(roster));
        assert_eq!(core.child_output(&thread, &first, "child", None, 1).unwrap(), Some(page("Original", None)));
        assert_eq!(core.child_output(&thread, &second, "child", None, 1).unwrap(), Some(page("New", None)));
    }

    #[test]
    fn rebuild_preserves_snapshots_and_deleted_parents_cannot_resurrect_them() {
        let (core, thread, binding) = setup();
        let roster = roster();
        core.save_child_roster(&thread, &binding, &roster).unwrap();
        core.save_child_history(&thread, &binding, "child", &[page("Durable", None)], None).unwrap();
        core.rebuild_projections().unwrap();
        assert_eq!(core.child_roster(&thread, &binding).unwrap(), Some(roster.clone()));
        assert_eq!(core.child_output(&thread, &binding, "child", None, 1).unwrap(), Some(page("Durable", None)));
        core.decide(&thread, &[DecidedEvent::ThreadDeleted]).unwrap();
        for _ in 0..2 {
            assert!(matches!(core.child_roster(&thread, &binding), Err(CoreError::UnknownThread(_))));
            assert!(core.save_child_roster(&thread, &binding, &roster).is_err());
            assert!(core.save_child_history(&thread, &binding, "child", &[page("Late", None)], None).is_err());
            let conn = core.conn();
            let rows: i64 = conn.query_row(
                "SELECT (SELECT count(*) FROM child_rosters) + (SELECT count(*) FROM child_histories)",
                [], |row| row.get(0),
            ).unwrap();
            assert_eq!(rows, 0);
            drop(conn);
            core.rebuild_projections().unwrap();
        }
    }

    #[test]
    fn invalid_or_partial_native_history_never_replaces_a_committed_snapshot() {
        let (core, thread, binding) = setup();
        let valid = page("😀", None);
        core.save_child_history(&thread, &binding, "child", &[valid.clone()], None).unwrap();
        let mut foreign = valid.clone();
        foreign.agent_id = "foreign".into();
        let mut surrogate = valid.clone();
        surrogate.spans[0].start = 1;
        let mut beyond = valid.clone();
        beyond.spans[0].end = 3;
        for pages in [vec![], vec![page("tail", Some(1))], vec![foreign],
            vec![surrogate], vec![beyond],
            vec![page("first", None), page("last", Some(2))]]
        {
            assert!(core.save_child_history(&thread, &binding, "child", &pages, None).is_err());
        }
        assert_eq!(core.child_output(&thread, &binding, "child", None, 1).unwrap(), Some(valid));
        assert!(core.child_output(&thread, &binding, "child", None, 0).is_err());
        assert!(core.child_output(&thread, &binding, "child", None, 501).is_err());
        assert!(core.child_output(&thread, &binding, "child", Some(MAX_SAFE_OFFSET + 1), 1).is_err());
        let mut duplicate = roster();
        duplicate.agents.push(duplicate.agents[0].clone());
        assert!(core.save_child_roster(&thread, &binding, &duplicate).is_err());
    }

    #[test]
    fn byte_bounded_pages_still_walk_all_lines() {
        let (core, thread, binding) = setup();
        let line = "😀".repeat(10_000);
        let pages = [page(&line, None), page(&line, Some(1)), page(&line, Some(2))];
        core.save_child_history(&thread, &binding, "child", &pages, None).unwrap();
        let mut offset = None;
        let mut seen = 0;
        loop {
            let output = core.child_output(&thread, &binding, "child", offset, 500).unwrap().unwrap();
            assert_eq!(output.text, line);
            assert!(output.text.len() <= MAX_PAGE_BYTES);
            assert_eq!((output.spans[0].start, output.spans[0].end), (0, 20_000));
            seen += 1;
            offset = output.next_offset;
            if offset.is_none() { break; }
        }
        assert_eq!(seen, 3);
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod page_boundary_tests {
    use super::*;

    fn page(text: &str, next_offset: Option<u64>) -> AgentOutput {
        AgentOutput { agent_id: "child".into(), text: text.into(), spans: Vec::new(), next_offset }
    }

    #[test]
    fn empty_lines_survive_native_page_assembly() {
        let full = normalize("child", &[
            page("first", None), page("", Some(1)), page("last\n", Some(2)),
        ]).unwrap();
        assert_eq!(full.text, "first\n\nlast\n");
        assert_eq!(paginate(full.clone(), Some(2), 1).unwrap(), page("", Some(1)));
        assert_eq!(paginate(full, None, 1).unwrap(), page("", Some(3)));
        let empty = normalize("child", &[page("", None)]).unwrap();
        assert_eq!(paginate(empty, None, 500).unwrap(), page("", None));
    }

    #[test]
    fn five_hundred_line_pages_have_exclusive_nonoverlapping_cursors() {
        let old_text = (0..500).map(|line| line.to_string()).collect::<Vec<_>>().join("\n");
        let full = normalize("child", &[page(&old_text, None), page("500", Some(500))]).unwrap();
        let newest = paginate(full.clone(), None, 500).unwrap();
        assert_eq!(newest.next_offset, Some(1));
        assert_eq!(newest.text.split('\n').count(), 500);
        assert!(newest.text.starts_with("1\n"));
        assert!(newest.text.ends_with("\n500"));
        assert_eq!(paginate(full, newest.next_offset, 500).unwrap(), page("0", None));
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod blank_span_tests {
    use super::*;

    #[test]
    fn native_span_crosses_a_page_containing_only_an_empty_line() {
        let mut first = AgentOutput {
            agent_id: "child".into(), text: "first".into(), next_offset: None,
            spans: vec![AgentOutputSpan {
                id: "reply".into(), role: "assistant".into(), tool: None,
                created_ms: 1, start: 0, end: 5,
            }],
        };
        let blank = AgentOutput {
            agent_id: "child".into(), text: String::new(), spans: Vec::new(), next_offset: Some(1),
        };
        let mut last = first.clone();
        last.text = "last".into();
        last.spans[0].end = 4;
        last.next_offset = Some(2);
        let combined = normalize("child", &[first.clone(), blank, last]).unwrap();
        assert_eq!(combined.text, "first\n\nlast");
        assert_eq!(combined.spans.len(), 1);
        assert_eq!(combined.spans[0].end, 11);
        first.text = combined.text.clone();
        first.spans[0].end = 11;
        assert_eq!(normalize("child", &[first]).unwrap(), combined);
    }
}
