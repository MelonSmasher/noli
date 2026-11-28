# SQLite query plans

Every SQL statement in Core (`crates/noli-core`, including the forge resource
cache) and in the Gateway (`crates/noli-gateway` and the server's
`crates/noli-server/src/gateway`) is planned with `EXPLAIN QUERY PLAN` by a
guard test. A statement on a recurring or interactive path must be served by
an index; a full scan or a temporary B-tree is allowed only when it is on the
reviewed allowlist with a reason (PERFORMANCE.md section 5).

## The guard

- `crates/noli-core/tests/query_plans.rs` (Core and the forge cache) and
  `crates/noli-gateway/tests/query_plans.rs` (Gateway), sharing
  `crates/noli-core/tests/support/query_plan_guard.rs`.
- Statements are discovered from production sources, not from a hand-kept
  list: every string literal that starts with upper-case `SELECT`, `INSERT`,
  `UPDATE`, `DELETE`, `WITH` or `REPLACE`, and every statement built by a
  `concat!` SQL macro. Test code is skipped. `format!` placeholders take the
  value of a same-file `&str` const; any other placeholder must be registered
  as an `Expansion` with every value its callers pass, or the guard fails. A
  new statement is therefore checked the moment it is written; a new composed
  statement fails until it is registered.
- A plan step fails if it is a `SCAN` of a table or index (`SCAN t`,
  `SCAN t USING [COVERING] INDEX i`) or a `USE TEMP B-TREE`, unless an `Allow`
  entry names that statement and exactly those steps. Scans of a bound JSON
  array (`json_each`), a constant row or a materialized subquery are
  proportional to their input and pass. Unused entries, and entries whose
  steps no longer match the plan, fail too: fixing a plan means deleting its
  entry.
- Noli never runs `ANALYZE`, so SQLite plans from the schema alone. The
  always-on tests plan against freshly migrated databases. The ignored
  production-sized tests build the 75,000-op Gateway ledger and a large
  synthetic Core journal (2,000 threads, 300,000 events and journal entries,
  200,000 timeline items, 40,000 turns and operations, 10,000 forge mutations,
  50,000 watch events), check that every plan is identical, and regenerate the
  tables below:

```sh
NOLI_QUERY_PLAN_DOC=1 cargo test --release -p noli-core --test query_plans -- --ignored --nocapture
NOLI_QUERY_PLAN_DOC=1 cargo test --release -p noli-gateway --test query_plans -- --ignored --nocapture
```

## Hot paths

| Path | Where |
| --- | --- |
| RPC reads | thread list, summaries and history (`store.rs`, `forge.rs`), approvals (`forge_approvals.rs`), task reads (`task_*.rs`), usage reads (`ledger/aggregate.rs`) |
| Stream events | event append and projection (`store.rs`, `projection.rs`), observed events |
| Timers | watch sweep (`task_watches_due`), schedule tick, worktree cleanup, model-catalog refresh, retention (`ledger/retention.rs`), telemetry, usage compaction |
| Replication | journal insert and exchange (`replica/journal.rs`), usage apply and compaction (`replica/usage.rs`, `replica/compaction.rs`), secrets sync |
| Dispatcher and watchers | `task_dispatcher.rs`, `task_watchers.rs`, `task_coordination.rs` |

Startup recovery, migrations, projection rebuilds and rare administrative
actions (project removal, runtime-state relocation, profile import) may scan;
their allowlist entries say so.

The usage and Metrics statements (`ledger/aggregate.rs`, `replica/usage.rs`
fleet reads and freshness, `rpc_usage.rs`) are audited by #286 and listed
here as such.

## Fixes

The Core and Gateway schemas include the indexes; four
statements changed shape without changing results (current binding, the
attachment identity check, proxy grant paging, and approval input pages,
which split into an every-subject walk and a per-subject seek of
`forge_approvals_subject`). Fast tests compare each with the old statement's
ordered results (`perf_tests.rs`). Before is the previous SQL
without the new indexes; after is the current SQL. Times are medians of nine
runs on the production-sized databases.

### Core

<!-- core-fixed:begin -->
| Statement | Plan before | Plan after | Before µs / VM steps | After µs / VM steps |
| --- | --- | --- | --- | --- |
| Busy check before automatic settlement (`is_busy`) | SCAN CONSTANT ROW<br>SCALAR SUBQUERY 1<br>SEARCH turns USING INDEX turns_thread_delivery_created (thread_id=? AND delivery=?)<br>SCALAR SUBQUERY 2<br>SEARCH input_requests USING COVERING INDEX input_requests_live_thread (thread_id=?)<br>SCALAR SUBQUERY 3<br>SCAN operations<br>SCALAR SUBQUERY 4<br>SEARCH thread_finish USING COVERING INDEX sqlite_autoindex_thread_finish_1 (thread_id=?) | SCAN CONSTANT ROW<br>SCALAR SUBQUERY 1<br>SEARCH turns USING INDEX turns_thread_delivery_created (thread_id=? AND delivery=?)<br>SCALAR SUBQUERY 2<br>SEARCH input_requests USING COVERING INDEX input_requests_live_thread (thread_id=?)<br>SCALAR SUBQUERY 3<br>SEARCH operations USING COVERING INDEX operations_thread_state (thread_id=? AND state=?)<br>SCALAR SUBQUERY 4<br>SEARCH thread_finish USING COVERING INDEX sqlite_autoindex_thread_finish_1 (thread_id=?) | 1321 / 120307 | 6 / 212 |
| Dispatcher native state | SCAN CONSTANT ROW<br>SCALAR SUBQUERY 1<br>SEARCH input_requests USING COVERING INDEX input_requests_live_thread (thread_id=?)<br>SCALAR SUBQUERY 2<br>SCAN operations<br>SCALAR SUBQUERY 3<br>SEARCH turns USING INDEX turns_thread_delivery_created (thread_id=? AND delivery=?) | SCAN CONSTANT ROW<br>SCALAR SUBQUERY 1<br>SEARCH input_requests USING COVERING INDEX input_requests_live_thread (thread_id=?)<br>SCALAR SUBQUERY 2<br>SEARCH operations USING COVERING INDEX operations_thread_state (thread_id=? AND state=?)<br>SCALAR SUBQUERY 3<br>SEARCH turns USING INDEX turns_thread_delivery_created (thread_id=? AND delivery=?) | 1320 / 120083 | 2 / 45 |
| Worktree cleanup candidates | SCAN t USING INDEX sqlite_autoindex_threads_1<br>CORRELATED SCALAR SUBQUERY 4<br>SEARCH 9-ROW VALUES CLAUSE<br>CORRELATED SCALAR SUBQUERY 1<br>SEARCH e USING COVERING INDEX events_thread_kind (thread_id=? AND kind=?)<br>CORRELATED SCALAR SUBQUERY 5<br>SCAN o<br>CORRELATED SCALAR SUBQUERY 6<br>SEARCH a USING COVERING INDEX accepted_effects_pending (thread_id=?)<br>CORRELATED SCALAR SUBQUERY 7<br>SEARCH r USING INDEX turns_thread_delivery_created (thread_id=?)<br>CORRELATED SCALAR SUBQUERY 8<br>SEARCH i USING COVERING INDEX input_requests_live_thread (thread_id=?)<br>CORRELATED SCALAR SUBQUERY 9<br>SEARCH f USING COVERING INDEX sqlite_autoindex_thread_finish_1 (thread_id=?) | SCAN t USING INDEX sqlite_autoindex_threads_1<br>CORRELATED SCALAR SUBQUERY 4<br>SEARCH 9-ROW VALUES CLAUSE<br>CORRELATED SCALAR SUBQUERY 1<br>SEARCH e USING COVERING INDEX events_thread_kind (thread_id=? AND kind=?)<br>CORRELATED SCALAR SUBQUERY 5<br>SEARCH o USING COVERING INDEX operations_thread_state (thread_id=? AND state=?)<br>CORRELATED SCALAR SUBQUERY 6<br>SEARCH a USING COVERING INDEX accepted_effects_pending (thread_id=?)<br>CORRELATED SCALAR SUBQUERY 7<br>SEARCH r USING INDEX turns_thread_created (thread_id=?)<br>CORRELATED SCALAR SUBQUERY 8<br>SEARCH i USING COVERING INDEX input_requests_live_thread (thread_id=?)<br>CORRELATED SCALAR SUBQUERY 9<br>SEARCH f USING COVERING INDEX sqlite_autoindex_thread_finish_1 (thread_id=?) | 3040594 / 321142830 | 19535 / 952830 |
| Live thread list (`list_threads`) | SCAN threads<br>USE TEMP B-TREE FOR ORDER BY | SCAN threads USING INDEX threads_live_activity | 108 / 11010 | 15 / 2008 |
| Current binding (summaries, child history) | SEARCH bindings USING INDEX bindings_thread (thread_id=?)<br>USE TEMP B-TREE FOR ORDER BY | SCAN CONSTANT ROW<br>SCALAR SUBQUERY 1<br>SEARCH bindings USING INDEX bindings_one_active (thread_id=?)<br>SCALAR SUBQUERY 2<br>SEARCH bindings USING INDEX bindings_thread (thread_id=?) | 2 / 45 | 1 / 21 |
| A thread's linked changes (`load_changes`) | SEARCH l USING INDEX sqlite_autoindex_change_links_1 (thread_id=?)<br>SEARCH s USING INDEX sqlite_autoindex_change_snapshots_1 (thread_id=? AND forge=? AND host=? AND repo_key=? AND number=?) LEFT-JOIN<br>USE TEMP B-TREE FOR ORDER BY | SEARCH l USING INDEX change_links_thread_order (thread_id=?)<br>SEARCH s USING INDEX sqlite_autoindex_change_snapshots_1 (thread_id=? AND forge=? AND host=? AND repo_key=? AND number=?) LEFT-JOIN | 2 / 94 | 1 / 68 |
| Approval input page, every subject (`forge_approval_inputs`) | SCAN m USING COVERING INDEX forge_mutations_thread<br>SEARCH a USING INDEX sqlite_autoindex_forge_approvals_1 (operation_id=?)<br>USE TEMP B-TREE FOR ORDER BY | SEARCH m USING COVERING INDEX forge_mutations_created ((created_ms,operation_id)>(?,?))<br>SEARCH a USING INDEX sqlite_autoindex_forge_approvals_1 (operation_id=?) | 1917 / 160461 | 7 / 449 |
| Approval input page, one of 100 subjects | SCAN m USING COVERING INDEX forge_mutations_thread<br>SEARCH a USING INDEX sqlite_autoindex_forge_approvals_1 (operation_id=?)<br>USE TEMP B-TREE FOR ORDER BY | SEARCH a USING INDEX forge_approvals_subject (owner_subject=? AND (created_ms,operation_id)>(?,?))<br>SEARCH m USING COVERING INDEX sqlite_autoindex_forge_mutations_1 (operation_id=?) | 3800 / 120957 | 7 / 484 |
| Pending approval snapshot | SCAN a<br>SEARCH m USING INDEX sqlite_autoindex_forge_mutations_1 (operation_id=?)<br>USE TEMP B-TREE FOR ORDER BY | SCAN a USING INDEX forge_approvals_pending<br>SEARCH m USING INDEX sqlite_autoindex_forge_mutations_1 (operation_id=?)<br>USE TEMP B-TREE FOR ORDER BY | 297 / 31414 | 53 / 1614 |
| Due watches (watch sweep timer) | SEARCH task_watches USING INDEX task_watches_due (state=? AND due_ms<?)<br>USE TEMP B-TREE FOR ORDER BY | SEARCH task_watches USING INDEX task_watches_due (due_ms<?) | 76 / 4739 | 6 / 311 |
| Schedule run owns the newest turn | SCAN CONSTANT ROW<br>SCALAR SUBQUERY 2<br>SEARCH t USING INDEX sqlite_autoindex_turns_1 (id=?)<br>SCALAR SUBQUERY 1<br>SEARCH turns USING INDEX turns_thread_delivery_created (thread_id=?)<br>USE TEMP B-TREE FOR ORDER BY<br>SEARCH b USING INDEX sqlite_autoindex_bindings_1 (id=?) | SCAN CONSTANT ROW<br>SCALAR SUBQUERY 2<br>SEARCH t USING INDEX sqlite_autoindex_turns_1 (id=?)<br>SCALAR SUBQUERY 1<br>SEARCH turns USING INDEX turns_thread_created (thread_id=?)<br>SEARCH b USING INDEX sqlite_autoindex_bindings_1 (id=?) | 7 / 297 | 1 / 38 |
| Attachment identity check | SCAN timeline USING COVERING INDEX timeline_binding | SEARCH timeline USING COVERING INDEX timeline_attachments (item_id=?) | 6087 / 606007 | 1 / 17 |
| Bound coordination domains | MERGE (UNION)<br>LEFT<br>SCAN task_coordination_bindings<br>USE TEMP B-TREE FOR ORDER BY<br>RIGHT<br>SEARCH task_coordination_known USING INDEX task_coordination_known_repository (repository_key=?)<br>USE TEMP B-TREE FOR ORDER BY | MERGE (UNION)<br>LEFT<br>SEARCH task_coordination_bindings USING INDEX task_coordination_bindings_repository (repository_key=?)<br>USE TEMP B-TREE FOR ORDER BY<br>RIGHT<br>SEARCH task_coordination_known USING INDEX task_coordination_known_repository (repository_key=?)<br>USE TEMP B-TREE FOR ORDER BY | 126 / 15728 | 10 / 881 |
| Proxy grant page | SCAN forge_proxy_grants USING INDEX sqlite_autoindex_forge_proxy_grants_1 | SEARCH forge_proxy_grants USING INDEX sqlite_autoindex_forge_proxy_grants_1 (grant_id>?) | 148 / 25473 | 3 / 320 |
| Proxy grant first page | SCAN forge_proxy_grants USING INDEX sqlite_autoindex_forge_proxy_grants_1 | SEARCH forge_proxy_grants USING INDEX sqlite_autoindex_forge_proxy_grants_1 (grant_id>?) | 3 / 366 | 3 / 321 |
<!-- core-fixed:end -->

Event inserts also planned a scan of `task_snapshot_changes` for the
foreign key `task_snapshot_changes.event_seq → events(seq)`;
`task_snapshot_changes_event` serves it.

### Gateway

`replica_applied` and `replica_policy_heads` reference
`replica_ops(author, seq)`, but neither had an index leading with those
columns. Each deleted operation (usage compaction pruning) scanned both tables
for its foreign-key check, and each journal insert planned the same scans.
The schema indexes them. `requests_retention` orders by
`(finished_ms, id)`: retention chunks sorted every request
sharing a `finished_ms`, and startup recovery finishes all interrupted
requests at one timestamp. `retention_chunks_stop_at_their_limit_among_equal_timestamps`
reads a 100-request chunk among 50,000 equal timestamps in the same VM steps
as among 1,000.

<!-- gateway-fixed:begin -->
| Statement | Without foreign-key indexes | With |
| --- | --- | --- |
| Prune 5,000 compacted ops of a 75,000-op journal (`compaction::prune` deletes) | 11270 ms | 24 ms |
<!-- gateway-fixed:end -->

## `json_extract` in `WHERE` and `ORDER BY`

No hot statement sorts by `json_extract`. Every hot filter on a JSON field is
either served by an expression index or applied to rows an index has already
narrowed to a handful:

| Statement | Served by |
| --- | --- |
| `forge_write_grants_for_subject` | expression index `forge_write_grants_owner` |
| `forge_approval_revoke_controller` (four updates) | partial expression indexes `forge_*_live_owner_controller`, `forge_*_live_issuer_controller` |
| `task_watch_set_allowlist` | expression index `task_watches_project` |
| `has_queued_input_after_effect` | expression index `events_effect_identity`, then one thread's queue items |
| `revoke_reference` | primary key `(reference_id, issued)`: at most two rows |
| `thread_open` dismissals in `projection.rs` (three updates) | `thread_open_one_pending`: at most one pending row per thread |
| `forge_approval_inputs` (subject and expiry filters) | `forge_mutations_created` page walk; the filters apply per page row |
| `forge_pending_approval_snapshot` (expiry) | `forge_approvals_pending`: pending approvals only |
| `UNMARKED_PENDING_ATTEMPTS` (`blocked_reason`) | `task_attempt_unsettled`: unsettled attempts only |
| `workspace_count` retention delete (`observation_json` state) | `task_dispatcher_items_closed` range of one project |
| `require_dependencies` (Gateway secrets sync) | `replica_pending` primary-key range |

The remaining filters are in startup recovery (`recover`).

## Measured exceptions (Core)

Reviewed scans and sorts on hot paths, measured on the production-sized Core
database.

<!-- core-measured:begin -->
| Statement | Rows | Median µs | VM steps |
| --- | --- | --- | --- |
| Live thread list (`list_threads`) | 500 | 15 | 2008 |
| Archive page (`list_archived_threads`) | 50 | 513 | 34564 |
| Referenced profiles (model catalog, every 10 min) | 2 | 83 | 6013 |
| Worktree cleanup candidates | 2000 | 19418 | 952830 |
| Unstarted thread_open children (each turn end) | 0 | 424 | 26012 |
| Pending approval snapshot (server snapshot) | 100 | 55 | 1614 |
| Claim a thread's pending watch events | 50 | 14 | 664 |
| A thread's watch summaries | 1 | 5 | 228 |
| A task's attempt history page | 10 | 4 | 154 |
<!-- core-measured:end -->

## Inventory

Every discovered statement with its plan. Flagged steps are bold and carry
their allowlist reason.

### Core and the forge cache

<!-- core-inventory:begin -->
#### `noli-core/src/child_history.rs`

| Site | Statement | Plan |
| --- | --- | --- |
| `save_child_roster` | `SELECT roster FROM child_rosters WHERE thread_id = ?1 AND binding_id = ?2` | SEARCH child_rosters USING INDEX sqlite_autoindex_child_rosters_1 (thread_id=? AND binding_id=?) |
| `save_child_roster` | `INSERT INTO child_rosters (thread_id, binding_id, roster) VALUES (?1, ?2, ?3) ON CONFLICT (thread_id, binding_id) DO UPDATE SET roster = excluded.roster` |  |
| `child_roster` | `SELECT roster FROM child_rosters WHERE thread_id = ?1 AND binding_id = ?2` | SEARCH child_rosters USING INDEX sqlite_autoindex_child_rosters_1 (thread_id=? AND binding_id=?) |
| `save_child_history` | `SELECT output, revision FROM child_histories WHERE thread_id = ?1 AND binding_id = ?2 AND agent_id = ?3` | SEARCH child_histories USING INDEX sqlite_autoindex_child_histories_1 (thread_id=? AND binding_id=? AND agent_id=?) |
| `save_child_history` | `UPDATE child_histories SET revision = ?4 WHERE thread_id = ?1 AND binding_id = ?2 AND agent_id = ?3` | SEARCH child_histories USING INDEX sqlite_autoindex_child_histories_1 (thread_id=? AND binding_id=? AND agent_id=?) |
| `save_child_history` | `INSERT INTO child_histories (thread_id, binding_id, agent_id, output, revision) VALUES (?1, ?2, ?3, ?4, ?5) ON CONFLICT (thread_id, binding_id, agent_id) DO ...` |  |
| `child_revision` | `SELECT revision FROM child_histories WHERE thread_id = ?1 AND binding_id = ?2 AND agent_id = ?3` | SEARCH child_histories USING INDEX sqlite_autoindex_child_histories_1 (thread_id=? AND binding_id=? AND agent_id=?) |
| `child_output` | `SELECT output FROM child_histories WHERE thread_id = ?1 AND binding_id = ?2 AND agent_id = ?3` | SEARCH child_histories USING INDEX sqlite_autoindex_child_histories_1 (thread_id=? AND binding_id=? AND agent_id=?) |

#### `noli-core/src/context_grants.rs`

| Site | Statement | Plan |
| --- | --- | --- |
| `current` | `SELECT EXISTS(SELECT 1 FROM threads t JOIN bindings b ON b.thread_id=t.id WHERE t.id=?1 AND t.deleted_ms IS NULL AND b.id=?2 AND b.state='active')` | SCAN CONSTANT ROW<br>SCALAR SUBQUERY 1<br>SEARCH b USING INDEX bindings_one_active (thread_id=?)<br>SEARCH t USING INDEX sqlite_autoindex_threads_1 (id=?) |
| `admitted` | `SELECT EXISTS(SELECT 1 FROM submitted_references s JOIN turns t ON t.id = s.turn_id JOIN bindings b ON b.id = t.binding_id AND b.thread_id = t.thread_id JOIN...` | SCAN CONSTANT ROW<br>SCALAR SUBQUERY 2<br>SEARCH s USING COVERING INDEX sqlite_autoindex_submitted_references_1 (reference_id=?)<br>SEARCH t USING INDEX sqlite_autoindex_turns_1 (id=?)<br>SEARCH b USING INDEX bindings_one_active (thread_id=?)<br>SEARCH l EXISTS USING INDEX sqlite_autoindex_timeline_1 (thread_id=? AND item_id=?)<br>SEARCH th USING INDEX sqlite_autoindex_threads_1 (id=?) |
| `load` | `SELECT grant_json FROM context_references WHERE reference_id=?1 AND issued=?2 AND revoked=0 AND (activated=1 OR expires_ms>?3 OR (issued=0 AND activated=0 AN...` | SEARCH context_references USING INDEX sqlite_autoindex_context_references_1 (reference_id=? AND issued=?)<br>CORRELATED SCALAR SUBQUERY 2<br>SEARCH s USING COVERING INDEX sqlite_autoindex_submitted_references_1 (reference_id=?)<br>SEARCH t USING INDEX sqlite_autoindex_turns_1 (id=?)<br>SEARCH b USING INDEX bindings_one_active (thread_id=?)<br>SEARCH l EXISTS USING INDEX sqlite_autoindex_timeline_1 (thread_id=? AND item_id=?)<br>SEARCH th USING INDEX sqlite_autoindex_threads_1 (id=?) |
| `store` | `SELECT grant_json,revoked FROM context_references WHERE reference_id=?1 AND issued=?2` | SEARCH context_references USING INDEX sqlite_autoindex_context_references_1 (reference_id=? AND issued=?) |
| `store` | `INSERT INTO context_references(reference_id,issued,grant_json,controller_id,expires_ms,activated) VALUES(?1,?2,?3,?4,?5,?6)` |  |
| `PENDING_COUNT` | `SELECT count(*) FROM context_references WHERE activated=0 AND revoked=0` | **SCAN context_references USING COVERING INDEX context_references_pending**<br>*Allowed:* the pending set, capped at PENDING_CAP (perf_tests) |
| `collect_abandoned_sql` | `DELETE FROM context_references WHERE issued=0 AND activated=0 AND revoked=0 AND expires_ms<=?1 AND NOT EXISTS(SELECT 1 FROM submitted_references s JOIN turns...` | SEARCH context_references USING INDEX context_references_pending (issued=? AND expires_ms<?)<br>CORRELATED SCALAR SUBQUERY 2<br>SEARCH s USING COVERING INDEX sqlite_autoindex_submitted_references_1 (reference_id=?)<br>SEARCH t USING INDEX sqlite_autoindex_turns_1 (id=?)<br>SEARCH b USING INDEX bindings_one_active (thread_id=?)<br>SEARCH l EXISTS USING INDEX sqlite_autoindex_timeline_1 (thread_id=? AND item_id=?)<br>SEARCH th USING INDEX sqlite_autoindex_threads_1 (id=?) |
| `bind_submitted_references` | `INSERT OR IGNORE INTO submitted_references(reference_id,turn_id) VALUES(?1,?2)` |  |
| `activate_submitted_references` | `UPDATE context_references SET activated=1 WHERE issued=0 AND revoked=0 AND reference_id IN (SELECT s.reference_id FROM submitted_references s WHERE s.turn_id...` | SEARCH context_references USING INDEX sqlite_autoindex_context_references_1 (reference_id=? AND issued=?)<br>LIST SUBQUERY 1<br>SEARCH s USING INDEX submitted_references_turn (turn_id=?) |
| `confirm_reference` | `UPDATE context_references SET activated=1 WHERE reference_id=?1 AND issued=1 AND revoked=0` | SEARCH context_references USING INDEX sqlite_autoindex_context_references_1 (reference_id=? AND issued=?) |
| `revoke_reference` | `UPDATE context_references SET revoked=1 WHERE reference_id=?1 AND ((issued=1 AND json_extract(grant_json,'$.source.thread_id')=?2) OR (issued=0 AND json_extr...` | MULTI-INDEX OR<br>INDEX 1<br>SEARCH context_references USING INDEX sqlite_autoindex_context_references_1 (reference_id=? AND issued=?)<br>INDEX 2<br>SEARCH context_references USING INDEX sqlite_autoindex_context_references_1 (reference_id=? AND issued=?) |
| `revoke_controller_references` | `UPDATE context_references SET revoked=1 WHERE issued=1 AND controller_id=?1` | SEARCH context_references USING INDEX context_references_controller (issued=? AND controller_id=?) |
| `reference_active` | `SELECT t.text,t.context_source FROM submitted_references s JOIN turns t ON t.id=s.turn_id WHERE s.reference_id=?1 AND t.thread_id=?2 AND t.binding_id=?3 AND ...` | SEARCH t USING INDEX turns_thread_created (thread_id=?)<br>SEARCH s USING COVERING INDEX sqlite_autoindex_submitted_references_1 (reference_id=? AND turn_id=?)<br>SEARCH l EXISTS USING INDEX sqlite_autoindex_timeline_1 (thread_id=? AND item_id=?) |
| `reference_status_record` | `SELECT grant_json,revoked,activated FROM context_references WHERE reference_id=?1 AND issued=?2` | SEARCH context_references USING INDEX sqlite_autoindex_context_references_1 (reference_id=? AND issued=?) |
| `pending_reference_confirmations` | `SELECT grant_json FROM context_references WHERE issued=0 AND revoked=0 AND activated=1 AND confirmed_source=0` | SEARCH context_references USING INDEX context_references_controller (issued=?) |
| `mark_reference_confirmed` | `UPDATE context_references SET confirmed_source=1 WHERE reference_id=?1 AND issued=0` | SEARCH context_references USING INDEX sqlite_autoindex_context_references_1 (reference_id=? AND issued=?) |
| `expired_issued_references` | `SELECT grant_json FROM context_references WHERE issued=1 AND revoked=0 AND activated=0 AND expires_ms<=?1 LIMIT ?2` | SEARCH context_references USING INDEX context_references_pending (issued=? AND expires_ms<?) |
| `purge_unused_reference` | `DELETE FROM context_references WHERE reference_id=?1 AND issued=1 AND revoked=0 AND activated=0 AND expires_ms<=?2` | SEARCH context_references USING INDEX sqlite_autoindex_context_references_1 (reference_id=? AND issued=?) |

#### `noli-core/src/forge.rs`

| Site | Statement | Plan |
| --- | --- | --- |
| `project_global` | `INSERT INTO app_settings (id, settings) VALUES (1, ?1) ON CONFLICT (id) DO UPDATE SET settings = excluded.settings WHERE app_settings.settings IS NOT exclude...` |  |
| `project_global` | `UPDATE projects SET is_git = ?2, default_branch = ?3 WHERE id = ?1` | SEARCH projects USING INDEX sqlite_autoindex_projects_1 (id=?) |
| `project_global` | `INSERT INTO project_forge (project_id, repository) VALUES (?1, ?2) ON CONFLICT (project_id) DO UPDATE SET repository = excluded.repository WHERE project_forg...` |  |
| `project_global` | `INSERT INTO project_forge (project_id, clone_state, clone_url, clone_settings) VALUES (?1, 'running', ?2, ?3) ON CONFLICT (project_id) DO UPDATE SET clone_st...` |  |
| `project_global` | `DELETE FROM project_clone_progress WHERE project_id = ?1` | SEARCH project_clone_progress USING INDEX sqlite_autoindex_project_clone_progress_1 (project_id=?) |
| `project_global` | `UPDATE project_forge SET clone_state = 'failed', clone_error = ?2 WHERE project_id = ?1` | SEARCH project_forge USING INDEX sqlite_autoindex_project_forge_1 (project_id=?) |
| `project_global` | `UPDATE project_forge SET clone_state = NULL, clone_error = NULL, clone_settings = NULL WHERE project_id = ?1` | SEARCH project_forge USING INDEX sqlite_autoindex_project_forge_1 (project_id=?) |
| `project_global` | `DELETE FROM project_clone_progress WHERE project_id = ?1` | SEARCH project_clone_progress USING INDEX sqlite_autoindex_project_clone_progress_1 (project_id=?) |
| `project_global` | `UPDATE projects SET is_git = ?2, default_branch = ?3 WHERE id = ?1` | SEARCH projects USING INDEX sqlite_autoindex_projects_1 (id=?) |
| `project_global` | `SELECT EXISTS(SELECT 1 FROM threads WHERE project_id = ?1 AND deleted_ms IS NULL)` | SCAN CONSTANT ROW<br>SCALAR SUBQUERY 1<br>**SCAN threads**<br>*Allowed:* project removal: a cancelled clone or a project whose folder is gone |
| `project_global` | `DELETE FROM task_watch_allowlist WHERE project_id = ?1` | SEARCH task_watch_allowlist USING INDEX sqlite_autoindex_task_watch_allowlist_1 (project_id=?) |
| `project_global` | `DELETE FROM projects WHERE id = ?1` | SEARCH projects USING INDEX sqlite_autoindex_projects_1 (id=?)<br>SEARCH task_watch_allowlist USING COVERING INDEX sqlite_autoindex_task_watch_allowlist_1 (project_id=?) |
| `project_global` | `DELETE FROM project_forge WHERE project_id = ?1` | SEARCH project_forge USING INDEX sqlite_autoindex_project_forge_1 (project_id=?) |
| `project_global` | `DELETE FROM project_clone_progress WHERE project_id = ?1` | SEARCH project_clone_progress USING INDEX sqlite_autoindex_project_clone_progress_1 (project_id=?) |
| `require_project` | `SELECT 1 FROM projects WHERE id = ?1` | SEARCH projects USING COVERING INDEX sqlite_autoindex_projects_1 (id=?) |
| `require_clone` | `SELECT clone_state FROM project_forge WHERE project_id = ?1` | SEARCH project_forge USING INDEX sqlite_autoindex_project_forge_1 (project_id=?) |
| `ensure_thread_row` | `INSERT INTO thread_forge (thread_id) VALUES (?1) ON CONFLICT (thread_id) DO NOTHING` |  |
| `settled` | `SELECT settled FROM thread_forge WHERE thread_id = ?1` | SEARCH thread_forge USING INDEX sqlite_autoindex_thread_forge_1 (thread_id=?) |
| `is_busy` | `SELECT 1 WHERE EXISTS (SELECT 1 FROM turns WHERE thread_id = ?1 AND delivery = 'prompt' AND state IN ('pending', 'sent', 'unknown')) OR EXISTS (SELECT 1 FROM...` | SCAN CONSTANT ROW<br>SCALAR SUBQUERY 1<br>SEARCH turns USING INDEX turns_thread_delivery_created (thread_id=? AND delivery=?)<br>SCALAR SUBQUERY 2<br>SEARCH input_requests USING COVERING INDEX input_requests_live_thread (thread_id=?)<br>SCALAR SUBQUERY 3<br>SEARCH operations USING COVERING INDEX operations_thread_state (thread_id=? AND state=?)<br>SCALAR SUBQUERY 4<br>SEARCH thread_finish USING COVERING INDEX sqlite_autoindex_thread_finish_1 (thread_id=?) |
| `validate_decision` | `SELECT state FROM threads WHERE id = ?1 AND deleted_ms IS NULL` | SEARCH threads USING INDEX sqlite_autoindex_threads_1 (id=?) |
| `validate_decision` | `SELECT state FROM threads WHERE id = ?1 AND deleted_ms IS NULL` | SEARCH threads USING INDEX sqlite_autoindex_threads_1 (id=?) |
| `validate_decision` | `SELECT snoozed_until_ms FROM thread_forge WHERE thread_id = ?1` | SEARCH thread_forge USING INDEX sqlite_autoindex_thread_forge_1 (thread_id=?) |
| `validate_decision` | `SELECT settings FROM app_settings WHERE id = 1` | SEARCH app_settings USING INTEGER PRIMARY KEY (rowid=?) |
| `validate_decision` | `SELECT max(t.created_ms, coalesce((SELECT max(created_ms) FROM turns WHERE thread_id = t.id), 0)) FROM threads t WHERE t.id = ?1` | SEARCH t USING INDEX sqlite_autoindex_threads_1 (id=?)<br>CORRELATED SCALAR SUBQUERY 1<br>SEARCH turns USING COVERING INDEX turns_thread_created (thread_id=?) |
| `project_thread` | `DELETE FROM change_links WHERE thread_id = ?1 AND link = 'branch' AND dismissed = 0 AND EXISTS(SELECT 1 FROM thread_forge WHERE thread_id = ?1 AND review_con...` | SEARCH change_links USING INDEX change_links_thread_order (thread_id=?)<br>SCALAR SUBQUERY 1<br>SEARCH thread_forge USING INDEX sqlite_autoindex_thread_forge_1 (thread_id=?) |
| `project_thread` | `UPDATE thread_forge SET review_context = ?2 WHERE thread_id = ?1` | SEARCH thread_forge USING INDEX sqlite_autoindex_thread_forge_1 (thread_id=?) |
| `project_thread` | `UPDATE thread_forge SET archived_ms = ?2, snoozed_until_ms = NULL WHERE thread_id = ?1` | SEARCH thread_forge USING INDEX sqlite_autoindex_thread_forge_1 (thread_id=?) |
| `project_thread` | `SELECT state FROM threads WHERE id = ?1` | SEARCH threads USING INDEX sqlite_autoindex_threads_1 (id=?) |
| `project_thread` | `UPDATE threads SET state = CASE WHEN EXISTS (SELECT 1 FROM turns WHERE thread_id = ?1) OR EXISTS (SELECT 1 FROM entries JOIN bindings ON bindings.id = entrie...` | SEARCH threads USING INDEX sqlite_autoindex_threads_1 (id=?)<br>SCALAR SUBQUERY 1<br>SEARCH turns USING COVERING INDEX turns_thread_created (thread_id=?)<br>SCALAR SUBQUERY 2<br>SEARCH bindings USING INDEX bindings_thread (thread_id=?)<br>SEARCH entries USING INDEX entries_order (binding_id=?) |
| `project_thread` | `UPDATE thread_forge SET archived_ms = NULL WHERE thread_id = ?1` | SEARCH thread_forge USING INDEX sqlite_autoindex_thread_forge_1 (thread_id=?) |
| `project_thread` | `UPDATE thread_forge SET settled = 1, settled_ms = ?2, reason = ?3, kept_active = 0, snoozed_until_ms = NULL WHERE thread_id = ?1` | SEARCH thread_forge USING INDEX sqlite_autoindex_thread_forge_1 (thread_id=?) |
| `project_thread` | `UPDATE thread_forge SET settled = 0, settled_ms = NULL, reason = NULL, kept_active = ?2 WHERE thread_id = ?1` | SEARCH thread_forge USING INDEX sqlite_autoindex_thread_forge_1 (thread_id=?) |
| `project_thread` | `UPDATE thread_forge SET snoozed_until_ms = ?2, settled = 0, settled_ms = NULL, reason = NULL, kept_active = 1 WHERE thread_id = ?1` | SEARCH thread_forge USING INDEX sqlite_autoindex_thread_forge_1 (thread_id=?) |
| `project_thread` | `UPDATE thread_forge SET snoozed_until_ms = NULL WHERE thread_id = ?1` | SEARCH thread_forge USING INDEX sqlite_autoindex_thread_forge_1 (thread_id=?) |
| `project_thread` | `UPDATE thread_forge SET auto_settle_disabled = ?2 WHERE thread_id = ?1` | SEARCH thread_forge USING INDEX sqlite_autoindex_thread_forge_1 (thread_id=?) |
| `project_thread` | `INSERT INTO change_links (thread_id, forge, host, repo_key, repository, number, link, dismissed, linked_ms, url) VALUES (?1, ?2, lower(?3), lower(?4), ?4, ?5...` |  |
| `project_thread` | `DELETE FROM change_links WHERE thread_id = ?1 AND forge = ?2 AND host = lower(?3) AND repo_key = lower(?4) AND number = ?5 AND link = 'branch' AND dismissed = 0` | SEARCH change_links USING INDEX sqlite_autoindex_change_links_1 (thread_id=? AND forge=? AND host=? AND repo_key=? AND number=?) |
| `project_thread` | `SELECT link FROM change_links WHERE thread_id = ?1 AND forge = ?2 AND host = lower(?3) AND repo_key = lower(?4) AND number = ?5 AND dismissed = 0` | SEARCH change_links USING INDEX sqlite_autoindex_change_links_1 (thread_id=? AND forge=? AND host=? AND repo_key=? AND number=?) |
| `project_thread` | `UPDATE change_links SET dismissed = 1 WHERE thread_id = ?1 AND forge = ?2 AND host = lower(?3) AND repo_key = lower(?4) AND number = ?5` | SEARCH change_links USING INDEX sqlite_autoindex_change_links_1 (thread_id=? AND forge=? AND host=? AND repo_key=? AND number=?) |
| `project_thread` | `DELETE FROM change_links WHERE thread_id = ?1 AND forge = ?2 AND host = lower(?3) AND repo_key = lower(?4) AND number = ?5` | SEARCH change_links USING INDEX sqlite_autoindex_change_links_1 (thread_id=? AND forge=? AND host=? AND repo_key=? AND number=?) |
| `fill_project` | `SELECT f.repository, f.clone_state, f.clone_error, p.detail, p.percent FROM project_forge f LEFT JOIN project_clone_progress p ON p.project_id = f.project_id...` | SEARCH f USING INDEX sqlite_autoindex_project_forge_1 (project_id=?)<br>SEARCH p USING INDEX sqlite_autoindex_project_clone_progress_1 (project_id=?) LEFT-JOIN |
| `fill_summary` | `SELECT settled, settled_ms, reason, kept_active, auto_settle_disabled, archived_ms, snoozed_until_ms FROM thread_forge WHERE thread_id = ?1` | SEARCH thread_forge USING INDEX sqlite_autoindex_thread_forge_1 (thread_id=?) |
| `fill_summary` | `SELECT status FROM thread_git WHERE thread_id = ?1` | SEARCH thread_git USING INDEX sqlite_autoindex_thread_git_1 (thread_id=?) |
| `load_changes` | `SELECT l.forge, l.host, l.repository, l.number, l.link, s.snapshot, l.url FROM change_links l LEFT JOIN change_snapshots s ON s.thread_id = l.thread_id AND s...` | SEARCH l USING INDEX change_links_thread_order (thread_id=?)<br>SEARCH s USING INDEX sqlite_autoindex_change_snapshots_1 (thread_id=? AND forge=? AND host=? AND repo_key=? AND number=?) LEFT-JOIN |
| `fill_batched_changes` | `SELECT l.thread_id, l.forge, l.host, l.repository, l.number, l.link, s.snapshot, l.url FROM change_links l LEFT JOIN change_snapshots s ON s.thread_id = l.th...` | SEARCH l USING INDEX change_links_thread_order (thread_id=?)<br>LIST SUBQUERY 1<br>SCAN json_each VIRTUAL TABLE INDEX 1:<br>SEARCH s USING INDEX sqlite_autoindex_change_snapshots_1 (thread_id=? AND forge=? AND host=? AND repo_key=? AND number=?) LEFT-JOIN<br>**USE TEMP B-TREE FOR LAST 2 TERMS OF ORDER BY**<br>*Allowed:* orders each requested thread's few links |
| `review_context_matches` | `SELECT review_context FROM thread_forge WHERE thread_id = ?1` | SEARCH thread_forge USING INDEX sqlite_autoindex_thread_forge_1 (thread_id=?) |
| `persisted_settings` | `SELECT settings FROM app_settings WHERE id = 1` | SEARCH app_settings USING INTEGER PRIMARY KEY (rowid=?) |
| `settings` | `SELECT settings FROM app_settings WHERE id = 1` | SEARCH app_settings USING INTEGER PRIMARY KEY (rowid=?) |
| `referenced_profiles` | `SELECT DISTINCT profile FROM threads` | **SCAN threads**<br>**USE TEMP B-TREE FOR DISTINCT**<br>*Allowed:* model-catalog refresh every 10 minutes and managed setup; measured |
| `latest_user_activity_ms` | `SELECT max(t.created_ms, coalesce((SELECT max(created_ms) FROM turns WHERE thread_id = t.id), 0)) FROM threads t WHERE t.id = ?1 AND t.deleted_ms IS NULL` | SEARCH t USING INDEX sqlite_autoindex_threads_1 (id=?)<br>CORRELATED SCALAR SUBQUERY 1<br>SEARCH turns USING COVERING INDEX turns_thread_created (thread_id=?) |
| `change_links` | `SELECT forge, host, repository, number, link, dismissed FROM change_links WHERE thread_id = ?1 ORDER BY linked_ms, number` | SEARCH change_links USING INDEX change_links_thread_order (thread_id=?) |
| `record_change_snapshot` | `SELECT 1 FROM change_links WHERE thread_id = ?1 AND forge = ?2 AND host = lower(?3) AND repo_key = lower(?4) AND number = ?5` | SEARCH change_links USING COVERING INDEX sqlite_autoindex_change_links_1 (thread_id=? AND forge=? AND host=? AND repo_key=? AND number=?) |
| `record_change_snapshot` | `SELECT snapshot FROM change_snapshots WHERE thread_id = ?1 AND forge = ?2 AND host = lower(?3) AND repo_key = lower(?4) AND number = ?5` | SEARCH change_snapshots USING INDEX sqlite_autoindex_change_snapshots_1 (thread_id=? AND forge=? AND host=? AND repo_key=? AND number=?) |
| `record_change_snapshot` | `INSERT INTO change_snapshots (thread_id, forge, host, repo_key, number, snapshot) VALUES (?1, ?2, lower(?3), lower(?4), ?5, ?6) ON CONFLICT (thread_id, forge...` |  |
| `record_git_status` | `SELECT status FROM thread_git WHERE thread_id = ?1` | SEARCH thread_git USING INDEX sqlite_autoindex_thread_git_1 (thread_id=?) |
| `record_git_status` | `INSERT INTO thread_git (thread_id, status) VALUES (?1, ?2) ON CONFLICT (thread_id) DO UPDATE SET status = excluded.status` |  |
| `record_clone_progress` | `INSERT INTO project_clone_progress (project_id, detail, percent) VALUES (?1, ?2, ?3) ON CONFLICT (project_id) DO UPDATE SET detail = excluded.detail, percent...` |  |
| `clone_spec` | `SELECT clone_state, clone_url, clone_settings FROM project_forge WHERE project_id = ?1` | SEARCH project_forge USING INDEX sqlite_autoindex_project_forge_1 (project_id=?) |
| `interrupted_clones` | `SELECT project_id FROM project_forge WHERE clone_state = 'running'` | **SCAN project_forge**<br>*Allowed:* startup recovery of interrupted clones; one row per project |
| `project_threads` | `SELECT id FROM threads WHERE project_id = ?1 AND deleted_ms IS NULL` | **SCAN threads**<br>*Allowed:* project removal, only once a project's folder is found gone |

#### `noli-core/src/forge_accounts.rs`

| Site | Statement | Plan |
| --- | --- | --- |
| `account_on` | `SELECT metadata FROM forge_accounts WHERE account_id=?1` | SEARCH forge_accounts USING INDEX sqlite_autoindex_forge_accounts_1 (account_id=?) |
| `binding_on` | `SELECT account_id,generation,reference FROM forge_actor_bindings WHERE origin_id=?1 AND repository_id=?2` | SEARCH forge_actor_bindings USING INDEX sqlite_autoindex_forge_actor_bindings_1 (origin_id=? AND repository_id=?) |
| `forge_accounts` | `SELECT metadata FROM forge_accounts ORDER BY origin_id,account_id` | **SCAN forge_accounts USING INDEX forge_accounts_origin**<br>**USE TEMP B-TREE FOR LAST TERM OF ORDER BY**<br>*Allowed:* configured forge accounts (a handful) |
| `compare_exchange_forge_account_fenced` | `INSERT INTO forge_accounts(account_id,origin_id,authorization_generation,state,metadata) VALUES(?1,?2,?3,?4,?5) ON CONFLICT(account_id) DO UPDATE SET authori...` |  |
| `bind_actor_on` | `SELECT account_id,generation FROM forge_actor_bindings WHERE origin_id=?1 AND repository_id=?2` | SEARCH forge_actor_bindings USING INDEX sqlite_autoindex_forge_actor_bindings_1 (origin_id=? AND repository_id=?) |
| `bind_actor_on` | `INSERT INTO forge_actor_bindings(origin_id,repository_id,account_id,generation,reference) VALUES(?1,?2,?3,?4,?5) ON CONFLICT(origin_id,repository_id) DO UPDA...` |  |

#### `noli-core/src/forge_approvals.rs`

| Site | Statement | Plan |
| --- | --- | --- |
| `controller_current` | `SELECT EXISTS(SELECT 1 FROM forge_approval_controller_revocations WHERE controller_id=?1 AND generation=?2)` | SCAN CONSTANT ROW<br>SCALAR SUBQUERY 1<br>SEARCH forge_approval_controller_revocations USING COVERING INDEX sqlite_autoindex_forge_approval_controller_revocations_1 (controller_id=? AND generation=?) |
| `owner_current` | `SELECT EXISTS(SELECT 1 FROM threads WHERE id=?1 AND deleted_ms IS NULL AND state!='archived')` | SCAN CONSTANT ROW<br>SCALAR SUBQUERY 1<br>SEARCH threads USING INDEX sqlite_autoindex_threads_1 (id=?) |
| `native_owner_live` | `SELECT EXISTS(SELECT 1 FROM bindings WHERE thread_id=?1 AND id=?2 AND native_session_id=?3 AND state='active') AND coalesce((SELECT max(process_generation) F...` | SCAN CONSTANT ROW<br>SCALAR SUBQUERY 1<br>SEARCH bindings USING INDEX sqlite_autoindex_bindings_1 (id=?)<br>SCALAR SUBQUERY 2<br>SEARCH events USING COVERING INDEX events_thread_process_generation (thread_id=?) |
| `account_current` | `SELECT metadata FROM forge_accounts WHERE account_id=?1 AND state='ready' AND authorization_generation=?2` | SEARCH forge_accounts USING INDEX sqlite_autoindex_forge_accounts_1 (account_id=?) |
| `binding_current` | `SELECT EXISTS(SELECT 1 FROM forge_actor_bindings WHERE origin_id=?1 AND repository_id=?2 AND account_id=?3 AND generation=?4 AND reference=?5)` | SCAN CONSTANT ROW<br>SCALAR SUBQUERY 1<br>SEARCH forge_actor_bindings USING INDEX sqlite_autoindex_forge_actor_bindings_1 (origin_id=? AND repository_id=?) |
| `load` | `SELECT a.binding_json,a.state,a.receipt_json,a.consumed_ms,c.authorization_json FROM forge_approvals a LEFT JOIN forge_write_claims c USING(operation_id) WHE...` | SEARCH a USING INDEX sqlite_autoindex_forge_approvals_1 (operation_id=?)<br>SEARCH c USING INDEX sqlite_autoindex_forge_write_claims_1 (operation_id=?) LEFT-JOIN |
| `grant_on` | `SELECT grant_json,consumed,revoked FROM forge_write_grants WHERE grant_id=?1` | SEARCH forge_write_grants USING INDEX sqlite_autoindex_forge_write_grants_1 (grant_id=?) |
| `APPROVAL_INPUTS` | `SELECT m.operation_id,m.created_ms FROM forge_mutations m JOIN forge_approvals a USING(operation_id) WHERE (?2=0 OR (a.state='pending' AND json_extract(a.bin...` | SEARCH m USING COVERING INDEX forge_mutations_created ((created_ms,operation_id)>(?,?))<br>SEARCH a USING INDEX sqlite_autoindex_forge_approvals_1 (operation_id=?) |
| `APPROVAL_INPUTS_FOR_SUBJECT` | `SELECT a.operation_id,a.created_ms FROM forge_approvals a JOIN forge_mutations m USING(operation_id) WHERE a.owner_subject=?1 AND (?2=0 OR (a.state='pending'...` | SEARCH a USING INDEX forge_approvals_subject (owner_subject=? AND (created_ms,operation_id)>(?,?))<br>SEARCH m USING COVERING INDEX sqlite_autoindex_forge_mutations_1 (operation_id=?) |
| `enroll` | `INSERT INTO forge_approvals(operation_id,binding_json,state,created_ms) VALUES(?1,?2,'pending',?3)` | SEARCH forge_write_claims USING COVERING INDEX sqlite_autoindex_forge_write_claims_1 (operation_id=?) |
| `claim_on` | `UPDATE forge_write_grants SET consumed=consumed+1 WHERE grant_id=?1 AND revoked=0 AND consumed<?2` | SEARCH forge_write_grants USING INDEX sqlite_autoindex_forge_write_grants_1 (grant_id=?) |
| `claim_on` | `UPDATE forge_approvals SET state='consumed',consumed_ms=?1 WHERE operation_id=?2` | SEARCH forge_approvals USING INDEX sqlite_autoindex_forge_approvals_1 (operation_id=?) |
| `claim_on` | `INSERT INTO forge_write_claims(operation_id,digest,prepared_revision,authorization_json,claimed_ms) VALUES(?1,?2,?3,?4,?5)` |  |
| `claim_on` | `UPDATE forge_mutations SET state='dispatched',revision=revision+1,updated_ms=?1 WHERE operation_id=?2 AND state='prepared' AND revision=?3` | SEARCH forge_mutations USING INDEX sqlite_autoindex_forge_mutations_1 (operation_id=?) |
| `cancel_on` | `UPDATE forge_approvals SET state='cancelled' WHERE operation_id=?1` | SEARCH forge_approvals USING INDEX sqlite_autoindex_forge_approvals_1 (operation_id=?) |
| `cancel_on` | `UPDATE forge_mutations SET state='failed',revision=revision+1,updated_ms=?1,detail='Cancelled before dispatch.' WHERE operation_id=?2 AND state='prepared'` | SEARCH forge_mutations USING INDEX sqlite_autoindex_forge_mutations_1 (operation_id=?) |
| `retire_unsent_on` | `SELECT a.state='cancelled' AND m.state='failed' AND NOT EXISTS(SELECT 1 FROM forge_write_claims c WHERE c.operation_id=a.operation_id) FROM forge_approvals a...` | SEARCH m USING INDEX sqlite_autoindex_forge_mutations_1 (operation_id=?)<br>SEARCH a USING INDEX sqlite_autoindex_forge_approvals_1 (operation_id=?)<br>CORRELATED SCALAR SUBQUERY 1<br>SEARCH c USING COVERING INDEX sqlite_autoindex_forge_write_claims_1 (operation_id=?) |
| `forge_pending_approval_snapshot` | `SELECT revision FROM forge_approval_projection WHERE singleton=1` | SEARCH forge_approval_projection USING INTEGER PRIMARY KEY (rowid=?) |
| `forge_pending_approval_snapshot` | `SELECT m.operation_id FROM forge_mutations m JOIN forge_approvals a USING(operation_id) WHERE a.state='pending' AND json_extract(a.binding_json,'$.expires_ms...` | **SCAN a USING INDEX forge_approvals_pending**<br>SEARCH m USING INDEX sqlite_autoindex_forge_mutations_1 (operation_id=?)<br>**USE TEMP B-TREE FOR ORDER BY**<br>*Allowed:* pending approvals only, sorted; measured |
| `forge_approval_revision` | `SELECT revision FROM forge_approval_projection WHERE singleton=1` | SEARCH forge_approval_projection USING INTEGER PRIMARY KEY (rowid=?) |
| `forge_write_grants_for_subject` | `SELECT grant_json,consumed,revoked,length(CAST(grant_json AS BLOB))+2048 FROM forge_write_grants WHERE json_extract(grant_json,'$.owner.subject')=?1 AND gran...` | SEARCH forge_write_grants USING INDEX forge_write_grants_owner (<expr>=? AND grant_id>?) |
| `forge_approval_decide` | `UPDATE forge_approvals SET state=?1,receipt_json=?2 WHERE operation_id=?3 AND state='pending'` | SEARCH forge_approvals USING INDEX sqlite_autoindex_forge_approvals_1 (operation_id=?) |
| `forge_approval_policy_approve` | `UPDATE forge_approvals SET state='approved',receipt_json=?1 WHERE operation_id=?2 AND state='pending'` | SEARCH forge_approvals USING INDEX sqlite_autoindex_forge_approvals_1 (operation_id=?) |
| `forge_write_grant_issue` | `INSERT INTO forge_write_grants(grant_id,grant_json) VALUES(?1,?2)` |  |
| `forge_write_grant_revoke` | `UPDATE forge_write_grants SET revoked=1 WHERE grant_id=?1` | SEARCH forge_write_grants USING INDEX sqlite_autoindex_forge_write_grants_1 (grant_id=?) |
| `forge_approval_revoke` | `UPDATE forge_approvals SET state='revoked' WHERE operation_id=?1` | SEARCH forge_approvals USING INDEX sqlite_autoindex_forge_approvals_1 (operation_id=?) |
| `forge_approval_revoke_controller` | `INSERT OR IGNORE INTO forge_approval_controller_revocations(controller_id,generation) VALUES(?1,?2)` |  |
| `forge_approval_revoke_controller` | `UPDATE forge_write_grants SET revoked=1 WHERE revoked=0 AND json_extract(grant_json,'$.owner.controller.controller_id')=?1 AND json_extract(grant_json,'$.own...` | SEARCH forge_write_grants USING INDEX forge_write_grants_live_owner_controller (<expr>=? AND <expr>=?) |
| `forge_approval_revoke_controller` | `UPDATE forge_write_grants SET revoked=1 WHERE revoked=0 AND json_extract(grant_json,'$.issuer.controller.controller_id')=?1 AND json_extract(grant_json,'$.is...` | SEARCH forge_write_grants USING INDEX forge_write_grants_live_issuer_controller (<expr>=? AND <expr>=?) |
| `forge_approval_revoke_controller` | `UPDATE forge_approvals SET state='revoked' WHERE state IN ('pending','approved') AND json_extract(binding_json,'$.owner.controller.controller_id')=?1 AND jso...` | SEARCH forge_approvals USING INDEX forge_approvals_live_owner_controller (<expr>=? AND <expr>=?) |
| `forge_approval_revoke_controller` | `UPDATE forge_approvals SET state='revoked' WHERE state IN ('pending','approved') AND json_extract(receipt_json,'$.user.controller.controller_id')=?1 AND json...` | SEARCH forge_approvals USING INDEX forge_approvals_live_issuer_controller (<expr>=? AND <expr>=?) |
| `forge_approval_transition` | `SELECT parent_id FROM forge_decomposition_steps WHERE operation_id=?1` | SEARCH forge_decomposition_steps USING INDEX sqlite_autoindex_forge_decomposition_steps_1 (operation_id=?) |

#### `noli-core/src/forge_cache.rs`

| Site | Statement | Plan |
| --- | --- | --- |
| `active` | `SELECT generation,revoked FROM actors WHERE account=?1` | SEARCH actors USING INDEX sqlite_autoindex_actors_1 (account=?) |
| `evict_excess` | `SELECT rows,bytes FROM cache_totals WHERE id=1` | SEARCH cache_totals USING INTEGER PRIMARY KEY (rowid=?) |
| `evict_excess` | `SELECT cache_key,bytes FROM resources ORDER BY checked_ms,cache_key LIMIT 1` | **SCAN resources USING INDEX resources_age**<br>*Allowed:* the first entry of the age index |
| `evict_excess` | `DELETE FROM resources WHERE cache_key=?1` | SEARCH resources USING INDEX sqlite_autoindex_resources_1 (cache_key=?) |
| `APPLICATION` | `SELECT count(*) FROM sqlite_schema WHERE type='table'` | **SCAN sqlite_schema**<br>*Allowed:* cache open |
| `reauthorize` | `SELECT generation,revoked FROM actors WHERE account=?1` | SEARCH actors USING INDEX sqlite_autoindex_actors_1 (account=?) |
| `reauthorize` | `SELECT count(*) FROM actors` | **SCAN actors USING COVERING INDEX sqlite_autoindex_actors_1**<br>*Allowed:* at most MAX_ACTORS (1,024) rows |
| `reauthorize` | `DELETE FROM resources WHERE account=?1` | SEARCH resources USING COVERING INDEX resources_account (account=?) |
| `reauthorize` | `INSERT INTO actors(account,generation,revoked) VALUES(?1,?2,0) ON CONFLICT(account) DO UPDATE SET generation=excluded.generation,revoked=0` |  |
| `purge_account` | `DELETE FROM resources WHERE account=?1` | SEARCH resources USING COVERING INDEX resources_account (account=?) |
| `purge_account` | `UPDATE actors SET revoked=1 WHERE account=?1` | SEARCH actors USING INDEX sqlite_autoindex_actors_1 (account=?) |
| `purge_account_generation` | `SELECT generation FROM actors WHERE account=?1` | SEARCH actors USING INDEX sqlite_autoindex_actors_1 (account=?) |
| `purge_account_generation` | `SELECT count(*) FROM actors` | **SCAN actors USING COVERING INDEX sqlite_autoindex_actors_1**<br>*Allowed:* at most MAX_ACTORS (1,024) rows |
| `purge_account_generation` | `DELETE FROM resources WHERE account=?1` | SEARCH resources USING COVERING INDEX resources_account (account=?) |
| `purge_account_generation` | `INSERT INTO actors(account,generation,revoked) VALUES(?1,?2,1) ON CONFLICT(account) DO UPDATE SET generation=excluded.generation,revoked=1` |  |
| `read` | `SELECT body,fetched_ms,checked_ms,validators FROM resources WHERE cache_key=?1 AND account=?2` | SEARCH resources USING INDEX sqlite_autoindex_resources_1 (cache_key=?) |
| `conditional` | `SELECT revision,validators FROM resources WHERE cache_key=?1 AND account=?2` | SEARCH resources USING INDEX sqlite_autoindex_resources_1 (cache_key=?) |
| `store_200` | `INSERT INTO resources(cache_key,account,body,fetched_ms,checked_ms,validators,revision,bytes) VALUES(?1,?2,?3,?4,?4,?5,?6,?7) ON CONFLICT(cache_key) DO UPDAT...` |  |
| `read_collection` | `SELECT body,fetched_ms,checked_ms,validators FROM resources WHERE cache_key=?1 AND account=?2` | SEARCH resources USING INDEX sqlite_autoindex_resources_1 (cache_key=?) |
| `conditional_collection` | `SELECT revision,validators FROM resources WHERE cache_key=?1 AND account=?2` | SEARCH resources USING INDEX sqlite_autoindex_resources_1 (cache_key=?) |
| `confirm_collection_304` | `SELECT body,fetched_ms,validators,checked_ms FROM resources WHERE cache_key=?1 AND account=?2 AND revision=?3` | SEARCH resources USING INDEX sqlite_autoindex_resources_1 (cache_key=?) |
| `confirm_collection_304` | `UPDATE resources SET checked_ms=?1 WHERE cache_key=?2` | SEARCH resources USING INDEX sqlite_autoindex_resources_1 (cache_key=?) |
| `store_collection_observation` | `SELECT 1 FROM resources WHERE cache_key=?1 AND account=?2 AND body=?3 AND validators=?4` | SEARCH resources USING INDEX sqlite_autoindex_resources_1 (cache_key=?) |
| `store_collection_observation` | `INSERT INTO resources(cache_key,account,body,fetched_ms,checked_ms,validators,revision,bytes) VALUES(?1,?2,?3,?4,?4,?5,?6,?7) ON CONFLICT(cache_key) DO UPDAT...` |  |
| `confirm_304` | `SELECT body,fetched_ms,validators,checked_ms FROM resources WHERE cache_key=?1 AND account=?2 AND revision=?3` | SEARCH resources USING INDEX sqlite_autoindex_resources_1 (cache_key=?) |
| `confirm_304` | `UPDATE resources SET checked_ms=?1 WHERE cache_key=?2` | SEARCH resources USING INDEX sqlite_autoindex_resources_1 (cache_key=?) |

#### `noli-core/src/forge_decomposition.rs`

| Site | Statement | Plan |
| --- | --- | --- |
| `binding_on` | `SELECT approval_digest,batch_json,admitted_ms,revoked FROM forge_decompositions WHERE operation_id=?1` | SEARCH forge_decompositions USING INDEX sqlite_autoindex_forge_decompositions_1 (operation_id=?) |
| `enroll_on` | `SELECT EXISTS(SELECT 1 FROM forge_decompositions WHERE operation_id=?1)` | SCAN CONSTANT ROW<br>SCALAR SUBQUERY 1<br>SEARCH forge_decompositions USING COVERING INDEX sqlite_autoindex_forge_decompositions_1 (operation_id=?) |
| `enroll_on` | `INSERT INTO forge_decompositions(operation_id,approval_digest,batch_json) VALUES(?1,?2,?3)` |  |
| `enroll_on` | `INSERT INTO forge_decomposition_steps(parent_id,ordinal,item_id,step,operation_id) VALUES(?1,?2,?3,?4,?5)` |  |
| `activate_on` | `UPDATE forge_decompositions SET admitted_ms=?1 WHERE operation_id=?2 AND approval_digest=?3 AND admitted_ms IS NULL AND revoked=0` | SEARCH forge_decompositions USING INDEX sqlite_autoindex_forge_decompositions_1 (operation_id=?) |
| `revoke_on` | `UPDATE forge_decompositions SET revoked=1 WHERE operation_id=?1` | SEARCH forge_decompositions USING INDEX sqlite_autoindex_forge_decompositions_1 (operation_id=?) |
| `step_id_on` | `SELECT operation_id FROM forge_decomposition_steps WHERE parent_id=?1 AND ordinal=?2 AND step=?3` | SEARCH forge_decomposition_steps USING INDEX sqlite_autoindex_forge_decomposition_steps_2 (parent_id=? AND ordinal=? AND step=?) |
| `claim_step_on` | `UPDATE forge_mutations SET state='dispatched',revision=?1,updated_ms=?2 WHERE operation_id=?3 AND state='prepared' AND revision=?4 AND identity_json=?5` | SEARCH forge_mutations USING INDEX sqlite_autoindex_forge_mutations_1 (operation_id=?) |
| `settle_on` | `SELECT d.admitted_ms IS NOT NULL,d.revoked OR json_extract(a.binding_json,'$.expires_ms')<=?3 FROM forge_decompositions d JOIN forge_approvals a USING(operat...` | SEARCH a USING INDEX sqlite_autoindex_forge_approvals_1 (operation_id=?)<br>SEARCH d USING INDEX sqlite_autoindex_forge_decompositions_1 (operation_id=?) |
| `settle_on` | `UPDATE forge_mutations SET state=?1,revision=revision+1,updated_ms=?2,evidence_json=?3,detail=?4 WHERE operation_id=?5 AND revision=?6` | SEARCH forge_mutations USING INDEX sqlite_autoindex_forge_mutations_1 (operation_id=?) |
| `steps_on` | `SELECT ordinal,item_id,step,operation_id FROM forge_decomposition_steps WHERE parent_id=?1 ORDER BY ordinal,CASE step WHEN 'create' THEN 0 ELSE 1 END` | SEARCH forge_decomposition_steps USING INDEX sqlite_autoindex_forge_decomposition_steps_2 (parent_id=?)<br>**USE TEMP B-TREE FOR LAST TERM OF ORDER BY**<br>*Allowed:* one parent's steps |

#### `noli-core/src/forge_identity.rs`

| Site | Statement | Plan |
| --- | --- | --- |
| `origin_on` | `SELECT configuration FROM forge_origins WHERE origin_id = ?1` | SEARCH forge_origins USING INDEX sqlite_autoindex_forge_origins_1 (origin_id=?) |
| `repository_on` | `SELECT observation, fetched_ms FROM forge_repositories WHERE origin_id = ?1 AND provider_id = ?2` | SEARCH forge_repositories USING INDEX sqlite_autoindex_forge_repositories_1 (origin_id=? AND provider_id=?) |
| `remote_binding_on` | `SELECT b.origin_id, b.provider_id, o.provider FROM project_forge_bindings b JOIN forge_origins o ON o.origin_id = b.origin_id WHERE b.project_id = ?1 AND b.r...` | SEARCH b USING INDEX sqlite_autoindex_project_forge_bindings_1 (project_id=? AND remote=? AND direction=? AND locator_key=?)<br>SEARCH o USING INDEX sqlite_autoindex_forge_origins_1 (origin_id=?) |
| `touch_repository_projects` | `SELECT DISTINCT b.project_id FROM project_forge_bindings b JOIN projects p ON p.id = b.project_id WHERE b.origin_id = ?1 AND b.provider_id = ?2` | SEARCH b USING COVERING INDEX project_forge_bindings_repository (origin_id=? AND provider_id=?)<br>SEARCH p USING COVERING INDEX sqlite_autoindex_projects_1 (id=?) |
| `put_repository_on` | `INSERT INTO forge_repositories (origin_id, provider_id, path, fetched_ms, observation) VALUES (?1, ?2, ?3, ?4, ?5) ON CONFLICT (origin_id, provider_id) DO UP...` |  |
| `put_repository_on` | `UPDATE forge_repositories SET fetched_ms = ?3 WHERE origin_id = ?1 AND provider_id = ?2 AND fetched_ms < ?3` | SEARCH forge_repositories USING INDEX sqlite_autoindex_forge_repositories_1 (origin_id=? AND provider_id=?) |
| `put_forge_ca_policy` | `SELECT pem FROM forge_ca_policies WHERE policy_ref = ?1` | SEARCH forge_ca_policies USING INDEX sqlite_autoindex_forge_ca_policies_1 (policy_ref=?) |
| `put_forge_ca_policy` | `INSERT INTO forge_ca_policies (policy_ref, pem) VALUES (?1, ?2)` |  |
| `forge_ca_policy` | `SELECT pem FROM forge_ca_policies WHERE policy_ref = ?1` | SEARCH forge_ca_policies USING INDEX sqlite_autoindex_forge_ca_policies_1 (policy_ref=?) |
| `put_forge_origin` | `INSERT INTO forge_origins (origin_id, provider, revision, ca_policy_ref, configuration) VALUES (?1, ?2, ?3, ?4, ?5) ON CONFLICT (origin_id) DO UPDATE SET rev...` | SEARCH forge_accounts USING COVERING INDEX forge_accounts_origin (origin_id=?)<br>SEARCH project_forge_bindings USING COVERING INDEX project_forge_bindings_repository (origin_id=?)<br>SEARCH forge_repositories USING COVERING INDEX forge_repositories_path (origin_id=?)<br>SEARCH forge_origin_probes USING COVERING INDEX sqlite_autoindex_forge_origin_probes_1 (origin_id=?) |
| `put_forge_origin` | `DELETE FROM forge_origin_probes WHERE origin_id = ?1` | SEARCH forge_origin_probes USING INDEX sqlite_autoindex_forge_origin_probes_1 (origin_id=?) |
| `put_forge_origin` | `UPDATE forge_repositories SET fetched_ms = 0 WHERE origin_id = ?1` | SEARCH forge_repositories USING INDEX forge_repositories_path (origin_id=?) |
| `forge_origins` | `SELECT configuration FROM forge_origins ORDER BY origin_id` | **SCAN forge_origins USING INDEX sqlite_autoindex_forge_origins_1**<br>*Allowed:* configured forge origins (a handful) |
| `forge_origin_probe` | `SELECT observation, checked_ms FROM forge_origin_probes WHERE origin_id = ?1` | SEARCH forge_origin_probes USING INDEX sqlite_autoindex_forge_origin_probes_1 (origin_id=?) |
| `put_forge_origin_probe` | `SELECT observation, checked_ms FROM forge_origin_probes WHERE origin_id = ?1` | SEARCH forge_origin_probes USING INDEX sqlite_autoindex_forge_origin_probes_1 (origin_id=?) |
| `put_forge_origin_probe` | `INSERT INTO forge_origin_probes (origin_id, checked_ms, observation) VALUES (?1, ?2, ?3) ON CONFLICT (origin_id) DO UPDATE SET checked_ms = excluded.checked_...` |  |
| `put_forge_origin_probe` | `UPDATE forge_origin_probes SET checked_ms = ?2 WHERE origin_id = ?1 AND checked_ms < ?2` | SEARCH forge_origin_probes USING INDEX sqlite_autoindex_forge_origin_probes_1 (origin_id=?) |
| `forge_repository_project_ids` | `SELECT DISTINCT p.id, p.name FROM project_forge_bindings b JOIN forge_origins o ON o.origin_id = b.origin_id JOIN projects p ON p.id = b.project_id WHERE b.o...` | SEARCH o USING INDEX sqlite_autoindex_forge_origins_1 (origin_id=?)<br>SEARCH b USING INDEX project_forge_bindings_repository (origin_id=? AND provider_id=?)<br>SEARCH p USING INDEX sqlite_autoindex_projects_1 (id=?)<br>**USE TEMP B-TREE FOR DISTINCT**<br>**USE TEMP B-TREE FOR ORDER BY**<br>*Allowed:* projects bound to one repository |
| `bind_forge_remote` | `INSERT INTO project_forge_bindings (project_id, remote, direction, locator_key, origin_id, provider_id) VALUES (?1, ?2, ?3, ?4, ?5, ?6) ON CONFLICT (project_...` |  |
| `bind_forge_remote` | `SELECT EXISTS(SELECT 1 FROM projects WHERE id = ?1)` | SCAN CONSTANT ROW<br>SCALAR SUBQUERY 1<br>SEARCH projects USING COVERING INDEX sqlite_autoindex_projects_1 (id=?) |
| `has_forge_review_context` | `SELECT EXISTS(SELECT 1 FROM thread_forge_bindings WHERE thread_id = ?1)` | SCAN CONSTANT ROW<br>SCALAR SUBQUERY 1<br>SEARCH thread_forge_bindings USING COVERING INDEX sqlite_autoindex_thread_forge_bindings_1 (thread_id=?) |
| `forge_review_context_matches` | `SELECT target, head, branch FROM thread_forge_bindings WHERE thread_id = ?1` | SEARCH thread_forge_bindings USING INDEX sqlite_autoindex_thread_forge_bindings_1 (thread_id=?) |
| `forge_review_context_matches` | `SELECT review_context FROM thread_forge WHERE thread_id = ?1` | SEARCH thread_forge USING INDEX sqlite_autoindex_thread_forge_1 (thread_id=?) |
| `forge_review_context_matches` | `SELECT EXISTS(SELECT 1 FROM project_forge_bindings WHERE project_id = ?1 AND direction = ?2 AND locator_key = ?3 AND origin_id = ?4 AND provider_id = ?5)` | SCAN CONSTANT ROW<br>SCALAR SUBQUERY 1<br>SEARCH project_forge_bindings USING INDEX project_forge_bindings_repository (origin_id=? AND provider_id=? AND project_id=?) |
| `bind_forge_review_context` | `DELETE FROM thread_forge_bindings WHERE thread_id = ?1` | SEARCH thread_forge_bindings USING INDEX sqlite_autoindex_thread_forge_bindings_1 (thread_id=?) |
| `bind_forge_review_context` | `INSERT INTO thread_forge_bindings (thread_id, target, head, branch) VALUES (?1, ?2, ?3, ?4) ON CONFLICT (thread_id) DO UPDATE SET target = excluded.target, h...` |  |
| `remove_forge_bindings` | `DELETE FROM project_forge_bindings WHERE project_id = ?1` | SEARCH project_forge_bindings USING COVERING INDEX sqlite_autoindex_project_forge_bindings_1 (project_id=?) |

#### `noli-core/src/forge_issue_drafts.rs`

| Site | Statement | Plan |
| --- | --- | --- |
| `forge_issue_draft` | `SELECT draft_json FROM forge_issue_drafts WHERE scope_key=?1 AND id=?2` | SEARCH forge_issue_drafts USING INDEX sqlite_autoindex_forge_issue_drafts_1 (id=?) |
| `save_forge_issue_draft` | `SELECT revision,created_ms FROM forge_issue_drafts WHERE scope_key=?1 AND id=?2` | SEARCH forge_issue_drafts USING INDEX sqlite_autoindex_forge_issue_drafts_1 (id=?) |
| `save_forge_issue_draft` | `UPDATE forge_issue_drafts SET revision=?1,draft_json=?2,updated_ms=?3 WHERE scope_key=?4 AND id=?5` | SEARCH forge_issue_drafts USING INDEX sqlite_autoindex_forge_issue_drafts_1 (id=?) |
| `save_forge_issue_draft` | `SELECT count(*) FROM forge_issue_drafts WHERE scope_key=?1` | SEARCH forge_issue_drafts USING COVERING INDEX forge_issue_drafts_scope (scope_key=?) |
| `save_forge_issue_draft` | `INSERT INTO forge_issue_drafts(id,scope_key,revision,draft_json,created_ms,updated_ms) VALUES (?1,?2,0,?3,?4,?4)` |  |
| `delete_forge_issue_draft` | `DELETE FROM forge_issue_drafts WHERE scope_key=?1 AND id=?2 AND revision=?3` | SEARCH forge_issue_drafts USING INDEX sqlite_autoindex_forge_issue_drafts_1 (id=?) |
| `list_forge_issue_drafts` | `SELECT draft_json FROM forge_issue_drafts WHERE scope_key=?1 AND id>?2 ORDER BY id LIMIT 9` | SEARCH forge_issue_drafts USING INDEX forge_issue_drafts_scope (scope_key=? AND id>?) |

#### `noli-core/src/forge_mutations.rs`

| Site | Statement | Plan |
| --- | --- | --- |
| `load` | `SELECT identity_json,state,revision,created_ms,updated_ms,evidence_json,detail, length(CAST(identity_json AS BLOB))+coalesce(length(CAST(evidence_json AS BLO...` | SEARCH forge_mutations USING INDEX sqlite_autoindex_forge_mutations_1 (operation_id=?) |
| `prepare_on` | `SELECT identity_json,state,revision,created_ms,updated_ms,evidence_json,detail, length(CAST(identity_json AS BLOB))+coalesce(length(CAST(evidence_json AS BLO...` | SEARCH forge_mutations USING INDEX sqlite_autoindex_forge_mutations_2 (command_id=?) |
| `prepare_on` | `INSERT INTO forge_mutations(operation_id,command_id,thread_id,target_key,identity_json,state,created_ms,updated_ms) VALUES (?1,?2,?3,?4,?5,'prepared',?6,?6)` |  |
| `forge_mutations_for_thread` | `SELECT identity_json,state,revision,created_ms,updated_ms,evidence_json,detail, length(CAST(identity_json AS BLOB))+coalesce(length(CAST(evidence_json AS BLO...` | SEARCH forge_mutations USING INDEX forge_mutations_target (thread_id=? AND target_key=? AND (created_ms,operation_id)<(?,?)) |
| `forge_mutations_for_thread` | `SELECT identity_json,state,revision,created_ms,updated_ms,evidence_json,detail, length(CAST(identity_json AS BLOB))+coalesce(length(CAST(evidence_json AS BLO...` | SEARCH forge_mutations USING INDEX forge_mutations_thread (thread_id=? AND (created_ms,operation_id)<(?,?)) |
| `forge_mutations_pending` | `SELECT identity_json,state,revision,created_ms,updated_ms,evidence_json,detail, length(CAST(identity_json AS BLOB))+coalesce(length(CAST(evidence_json AS BLO...` | SEARCH forge_mutations USING INDEX forge_mutations_pending ((created_ms,operation_id)>(?,?)) |
| `forge_mutation_transition_guarded` | `UPDATE forge_mutations SET state=?1,revision=revision+1,evidence_json=?2,detail=?3,updated_ms=?4 WHERE operation_id=?5 AND state=?6 AND revision=?7` | SEARCH forge_mutations USING INDEX sqlite_autoindex_forge_mutations_1 (operation_id=?) |

#### `noli-core/src/forge_proxy.rs`

| Site | Statement | Plan |
| --- | --- | --- |
| `GRANT_PAGE` | `SELECT grant_json,revoked_ms FROM forge_proxy_grants WHERE grant_id>coalesce(?1,'') ORDER BY grant_id LIMIT 51` | SEARCH forge_proxy_grants USING INDEX sqlite_autoindex_forge_proxy_grants_1 (grant_id>?) |
| `grant_on` | `SELECT grant_json,revoked_ms FROM forge_proxy_grants WHERE grant_id=?1` | SEARCH forge_proxy_grants USING INDEX sqlite_autoindex_forge_proxy_grants_1 (grant_id=?) |
| `authorize_on` | `SELECT metadata FROM forge_accounts WHERE account_id=?1` | SEARCH forge_accounts USING INDEX sqlite_autoindex_forge_accounts_1 (account_id=?) |
| `forge_proxy_issue` | `INSERT INTO forge_proxy_grants(grant_id,peer,account_id,expires_ms,grant_json) VALUES(?1,?2,?3,?4,?5)` |  |
| `forge_proxy_revoke` | `UPDATE forge_proxy_grants SET revoked_ms=COALESCE(revoked_ms,?2) WHERE grant_id=?1` | SEARCH forge_proxy_grants USING INDEX sqlite_autoindex_forge_proxy_grants_1 (grant_id=?) |
| `forge_proxy_provenance` | `SELECT grant_id,caller_json FROM forge_proxy_operations WHERE operation_id=?1` | SEARCH forge_proxy_operations USING INDEX sqlite_autoindex_forge_proxy_operations_1 (operation_id=?) |
| `record_provenance_on` | `INSERT INTO forge_proxy_operations(operation_id,grant_id,caller_json) VALUES(?1,?2,?3) ON CONFLICT(operation_id) DO NOTHING` |  |
| `record_provenance_on` | `SELECT grant_id,caller_json FROM forge_proxy_operations WHERE operation_id=?1` | SEARCH forge_proxy_operations USING INDEX sqlite_autoindex_forge_proxy_operations_1 (operation_id=?) |
| `route_on` | `SELECT revision,route_json FROM forge_proxy_routes WHERE thread_id=?1` | SEARCH forge_proxy_routes USING INDEX sqlite_autoindex_forge_proxy_routes_1 (thread_id=?) |
| `forge_proxy_set_route` | `SELECT EXISTS(SELECT 1 FROM threads WHERE id=?1 AND deleted_ms IS NULL AND state!='archived')` | SCAN CONSTANT ROW<br>SCALAR SUBQUERY 1<br>SEARCH threads USING INDEX sqlite_autoindex_threads_1 (id=?) |
| `forge_proxy_set_route` | `INSERT INTO forge_proxy_routes(thread_id,revision,route_json) VALUES(?1,?2,?3) ON CONFLICT(thread_id) DO UPDATE SET revision=excluded.revision,route_json=exc...` |  |

#### `noli-core/src/journal.rs`

| Site | Statement | Plan |
| --- | --- | --- |
| `append` | `INSERT INTO journal (kind, thread_id, project_id, item_id, created_ms) VALUES (?1, ?2, ?3, ?4, ?5) RETURNING position` |  |
| `append_queue` | `UPDATE journal SET queue_json = ?2 WHERE position = ?1` | SEARCH journal USING INTEGER PRIMARY KEY (rowid=?) |
| `bump` | `INSERT INTO revisions (aggregate, position) VALUES (?1, ?2) ON CONFLICT (aggregate) DO UPDATE SET position = excluded.position` |  |
| `forget` | `DELETE FROM revisions WHERE aggregate = ?1` | SEARCH revisions USING INDEX sqlite_autoindex_revisions_1 (aggregate=?) |
| `revision` | `SELECT position FROM revisions WHERE aggregate = ?1` | SEARCH revisions USING INDEX sqlite_autoindex_revisions_1 (aggregate=?) |
| `head` | `SELECT seq FROM sqlite_sequence WHERE name = 'journal'` | **SCAN sqlite_sequence**<br>*Allowed:* one row per AUTOINCREMENT table |
| `floor` | `SELECT floor FROM journal_meta WHERE id = 1` | SEARCH journal_meta USING INTEGER PRIMARY KEY (rowid=?) |
| `prune` | `DELETE FROM journal WHERE position <= ?1` | SEARCH journal USING INTEGER PRIMARY KEY (rowid<?) |
| `prune` | `UPDATE journal_meta SET floor = max(floor, ?1) WHERE id = 1` | SEARCH journal_meta USING INTEGER PRIMARY KEY (rowid=?) |
| `after` | `SELECT position, kind, thread_id, project_id, item_id, queue_json FROM journal WHERE position > ?1 ORDER BY position LIMIT 500` | SEARCH journal USING INTEGER PRIMARY KEY (rowid>?) |
| `after` | `SELECT position, kind, thread_id, project_id, item_id, queue_json FROM journal WHERE kind IN ('project', 'project_removed', 'thread', 'clone_finished') AND p...` | SEARCH journal USING INDEX journal_kind (kind=? AND position>?)<br>**USE TEMP B-TREE FOR ORDER BY**<br>*Allowed:* merges four journal_kind ranges after the client's cursor: proportional to new entries |
| `after` | `SELECT position, kind, thread_id, project_id, item_id, queue_json FROM journal WHERE thread_id = ?2 AND kind IN ('thread', 'timeline', 'queued') AND position...` | SEARCH journal USING INDEX journal_thread (thread_id=? AND position>?) |
| `after` | `SELECT position, kind, thread_id, project_id, item_id, queue_json FROM journal WHERE kind = 'settings' AND position > ?1 ORDER BY position LIMIT 500` | SEARCH journal USING INDEX journal_kind (kind=? AND position>?) |
| `count_after` | `SELECT count(*) FROM journal WHERE position > ?1` | SEARCH journal USING INTEGER PRIMARY KEY (rowid>?) |
| `count_after` | `SELECT count(*) FROM journal WHERE kind IN ('project', 'project_removed', 'thread', 'clone_finished') AND position > ?1` | SEARCH journal USING COVERING INDEX journal_kind (kind=? AND position>?) |
| `count_after` | `SELECT count(*) FROM journal WHERE thread_id = ?2 AND kind IN ('thread', 'timeline', 'queued') AND position > ?1` | SEARCH journal USING INDEX journal_thread (thread_id=? AND position>?) |
| `count_after` | `SELECT count(*) FROM journal WHERE kind = 'settings' AND position > ?1` | SEARCH journal USING COVERING INDEX journal_kind (kind=? AND position>?) |

#### `noli-core/src/message_queue.rs`

| Site | Statement | Plan |
| --- | --- | --- |
| `load` | `SELECT state FROM message_queues WHERE thread_id = ?1` | SEARCH message_queues USING INDEX sqlite_autoindex_message_queues_1 (thread_id=?) |
| `validate_admission` | `SELECT COALESCE((SELECT json_array_length(state, '$.items') FROM message_queues WHERE thread_id = ?1), 0) >= ?3 AND NOT EXISTS(SELECT 1 FROM queued_message_i...` | SCAN CONSTANT ROW<br>SCALAR SUBQUERY 1<br>SEARCH message_queues USING INDEX sqlite_autoindex_message_queues_1 (thread_id=?)<br>SCALAR SUBQUERY 2<br>SEARCH queued_message_identities USING COVERING INDEX sqlite_autoindex_queued_message_identities_1 (id=?) |
| `project` | `INSERT OR IGNORE INTO queued_message_identities(id,thread_id,accepted_seq) VALUES (?1,?2,?3)` |  |
| `project` | `UPDATE threads SET state = 'active' WHERE id = ?1 AND state = 'draft'` | SEARCH threads USING INDEX sqlite_autoindex_threads_1 (id=?) |
| `project` | `SELECT EXISTS(SELECT 1 FROM accepted_effects WHERE thread_id=?1 AND held=1) OR EXISTS(SELECT 1 FROM operations WHERE thread_id=?1 AND state='pending' AND hel...` | SCAN CONSTANT ROW<br>SCALAR SUBQUERY 1<br>SEARCH accepted_effects USING COVERING INDEX accepted_effects_held (thread_id=?)<br>SCALAR SUBQUERY 2<br>SEARCH operations USING COVERING INDEX operations_thread_pending (thread_id=? AND held=?) |
| `project` | `SELECT EXISTS(SELECT 1 FROM accepted_effects WHERE thread_id=?1 AND held=1) OR EXISTS(SELECT 1 FROM operations WHERE thread_id=?1 AND state='pending' AND hel...` | SCAN CONSTANT ROW<br>SCALAR SUBQUERY 1<br>SEARCH accepted_effects USING COVERING INDEX accepted_effects_held (thread_id=?)<br>SCALAR SUBQUERY 2<br>SEARCH operations USING COVERING INDEX operations_thread_pending (thread_id=? AND held=?) |
| `project` | `INSERT INTO message_queues (thread_id, state) VALUES (?1, ?2) ON CONFLICT(thread_id) DO UPDATE SET state = excluded.state` |  |

#### `noli-core/src/migrate.rs`

| Site | Statement | Plan |
| --- | --- | --- |
| `has_content` | `SELECT count(*) FROM sqlite_schema` | **SCAN sqlite_master**<br>*Allowed:* migration backup decision |

#### `noli-core/src/projection.rs`

| Site | Statement | Plan |
| --- | --- | --- |
| `ATTACHMENT_EXISTS` | `SELECT 1 FROM timeline WHERE item_id = ?1 AND item_id >= 'attachment:' AND item_id < 'attachment;'` | SEARCH timeline USING COVERING INDEX timeline_attachments (item_id=?) |
| `project_decided` | `INSERT INTO projects (id, name, path, is_git, default_branch, created_ms) VALUES (?1, ?2, ?3, ?4, ?5, ?6)` |  |
| `project_decided` | `DELETE FROM change_links WHERE thread_id = ?1 AND link = 'branch' AND dismissed = 0 AND forge IN ('github', 'gitlab') AND EXISTS (SELECT 1 FROM threads t JOI...` | SEARCH change_links USING INDEX sqlite_autoindex_change_links_1 (thread_id=? AND forge=?)<br>SCALAR SUBQUERY 1<br>SEARCH t USING INDEX sqlite_autoindex_threads_1 (id=?)<br>SEARCH p USING INDEX sqlite_autoindex_projects_1 (id=?) |
| `project_decided` | `UPDATE threads SET workspace_branch = ?2 WHERE id = ?1 AND workspace_kind = 'checkout' AND deleted_ms IS NULL` | SEARCH threads USING INDEX sqlite_autoindex_threads_1 (id=?) |
| `project_decided` | `SELECT 1 FROM threads WHERE id = ?1` | SEARCH threads USING COVERING INDEX sqlite_autoindex_threads_1 (id=?) |
| `project_decided` | `SELECT 1 FROM projects WHERE id = ?1` | SEARCH projects USING COVERING INDEX sqlite_autoindex_projects_1 (id=?) |
| `project_decided` | `INSERT INTO threads (id, project_id, title, state, workspace_kind, workspace_path, workspace_branch, workspace_base, approval, model, thinking, created_ms, l...` |  |
| `project_decided` | `SELECT 1 FROM threads WHERE id = ?1 AND deleted_ms IS NULL` | SEARCH threads USING INDEX sqlite_autoindex_threads_1 (id=?) |
| `project_decided` | `SELECT 1 FROM turns WHERE thread_id = ?1` | SEARCH turns USING COVERING INDEX turns_thread_created (thread_id=?) |
| `project_decided` | `SELECT model FROM threads WHERE id = ?1` | SEARCH threads USING INDEX sqlite_autoindex_threads_1 (id=?) |
| `project_decided` | `UPDATE threads SET model = ?2, thinking = ?3 WHERE id = ?1` | SEARCH threads USING INDEX sqlite_autoindex_threads_1 (id=?) |
| `project_decided` | `INSERT INTO thread_presentation (thread_id, state) VALUES (?1, ?2) ON CONFLICT(thread_id) DO UPDATE SET state = excluded.state` |  |
| `project_decided` | `SELECT 1 FROM bindings WHERE id = ?1 AND state = 'active'` | SEARCH bindings USING INDEX sqlite_autoindex_bindings_1 (id=?) |
| `project_decided` | `INSERT INTO thread_presentation (thread_id, state) VALUES (?1, ?2) ON CONFLICT(thread_id) DO UPDATE SET state = excluded.state` |  |
| `project_decided` | `DELETE FROM thread_finish WHERE thread_id = ?1` | SEARCH thread_finish USING INDEX sqlite_autoindex_thread_finish_1 (thread_id=?) |
| `project_decided` | `SELECT id FROM bindings WHERE thread_id=?1 AND state='active'` | SEARCH bindings USING INDEX bindings_one_active (thread_id=?) |
| `project_decided` | `INSERT INTO task_snapshot_pending (thread_id, seq) VALUES (?1, ?2)` |  |
| `project_decided` | `SELECT EXISTS(SELECT 1 FROM bindings b JOIN threads t ON t.id=b.thread_id WHERE b.thread_id=?1 AND b.id=?2 AND b.native_session_id=?3 AND b.state='active' AN...` | SCAN CONSTANT ROW<br>SCALAR SUBQUERY 1<br>SEARCH b USING INDEX bindings_one_active (thread_id=?)<br>SEARCH t USING INDEX sqlite_autoindex_threads_1 (id=?) |
| `project_decided` | `SELECT pending_json FROM thread_open WHERE thread_id=?1 AND request_id=?2` | SEARCH thread_open USING INDEX sqlite_autoindex_thread_open_1 (thread_id=? AND request_id=?) |
| `project_decided` | `INSERT INTO thread_open(thread_id,request_id,pending_json,state) VALUES(?1,?2,?3,'pending')` |  |
| `project_decided` | `UPDATE thread_open SET state=?3,created_thread_id=?4 WHERE thread_id=?1 AND request_id=?2 AND state='pending'` | SEARCH thread_open USING INDEX sqlite_autoindex_thread_open_1 (thread_id=? AND request_id=?) |
| `project_decided` | `SELECT EXISTS (SELECT 1 FROM threads t JOIN bindings b ON b.thread_id = t.id WHERE t.id = ?1 AND t.deleted_ms IS NULL AND t.state <> 'archived' AND b.id = ?2...` | SCAN CONSTANT ROW<br>SCALAR SUBQUERY 2<br>SEARCH t USING INDEX sqlite_autoindex_threads_1 (id=?)<br>CORRELATED SCALAR SUBQUERY 1<br>SEARCH f USING INDEX sqlite_autoindex_thread_forge_1 (thread_id=?)<br>SEARCH b USING INDEX bindings_one_active (thread_id=?) |
| `project_decided` | `SELECT request_id, action, binding_id, session_id, generation, requested_ms FROM thread_finish WHERE thread_id = ?1` | SEARCH thread_finish USING INDEX sqlite_autoindex_thread_finish_1 (thread_id=?) |
| `project_decided` | `INSERT INTO thread_finish (thread_id, request_id, action, binding_id, session_id, generation, requested_ms) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)` |  |
| `project_decided` | `DELETE FROM thread_finish WHERE thread_id = ?1 AND request_id = ?2` | SEARCH thread_finish USING INDEX sqlite_autoindex_thread_finish_1 (thread_id=?) |
| `project_decided` | `UPDATE thread_open SET state='dismissed' WHERE thread_id=?1 AND request_id=?2 AND state='pending'` | SEARCH thread_open USING INDEX sqlite_autoindex_thread_open_1 (thread_id=? AND request_id=?) |
| `project_decided` | `UPDATE threads SET title = ?2 WHERE id = ?1` | SEARCH threads USING INDEX sqlite_autoindex_threads_1 (id=?) |
| `project_decided` | `DELETE FROM message_queues WHERE thread_id = ?1` | SEARCH message_queues USING INDEX sqlite_autoindex_message_queues_1 (thread_id=?) |
| `project_decided` | `DELETE FROM child_rosters WHERE thread_id = ?1` | SEARCH child_rosters USING INDEX sqlite_autoindex_child_rosters_1 (thread_id=?) |
| `project_decided` | `DELETE FROM child_histories WHERE thread_id = ?1` | SEARCH child_histories USING INDEX sqlite_autoindex_child_histories_1 (thread_id=?) |
| `project_decided` | `DELETE FROM thread_finish WHERE thread_id = ?1` | SEARCH thread_finish USING INDEX sqlite_autoindex_thread_finish_1 (thread_id=?) |
| `project_decided` | `UPDATE thread_open SET state='dismissed' WHERE thread_id=?1 AND state='pending'` | SEARCH thread_open USING INDEX thread_open_one_pending (thread_id=?) |
| `project_decided` | `UPDATE threads SET deleted_ms = ?2 WHERE id = ?1` | SEARCH threads USING INDEX sqlite_autoindex_threads_1 (id=?) |
| `project_decided` | `UPDATE operations SET state = 'abandoned', error = NULL, updated_ms = ?2 WHERE thread_id = ?1 AND state IN ('pending', 'dispatch_started')` | SEARCH operations USING INDEX operations_thread_state (thread_id=? AND state=?) |
| `project_decided` | `UPDATE input_requests SET state = 'expired' WHERE thread_id = ?1 AND state = 'live'` | SEARCH input_requests USING INDEX input_requests_live_thread (thread_id=?) |
| `project_decided` | `DELETE FROM thread_finish WHERE thread_id = ?1` | SEARCH thread_finish USING INDEX sqlite_autoindex_thread_finish_1 (thread_id=?) |
| `project_decided` | `UPDATE thread_open SET state='dismissed' WHERE thread_id=?1 AND state='pending'` | SEARCH thread_open USING INDEX thread_open_one_pending (thread_id=?) |
| `project_decided` | `UPDATE threads SET state = 'archived' WHERE id = ?1` | SEARCH threads USING INDEX sqlite_autoindex_threads_1 (id=?) |
| `project_decided` | `UPDATE threads SET unread = 0 WHERE id = ?1` | SEARCH threads USING INDEX sqlite_autoindex_threads_1 (id=?) |
| `project_decided` | `UPDATE threads SET approval = ?2, model = ?3, thinking = ?4, profile = ?5, auto_compaction = ?6, prewalk = ?7, extended_context = ?8 WHERE id = ?1` | SEARCH threads USING INDEX sqlite_autoindex_threads_1 (id=?) |
| `project_decided` | `SELECT thread_id FROM bindings WHERE id = ?1` | SEARCH bindings USING INDEX sqlite_autoindex_bindings_1 (id=?) |
| `project_decided` | `UPDATE bindings SET state = 'superseded' WHERE thread_id = ?1 AND state = 'active' AND id <> ?2` | SEARCH bindings USING INDEX bindings_one_active (thread_id=?) |
| `project_decided` | `UPDATE bindings SET native_session_id = ?2, resume_handle = ?3, state = 'active', live_turn_id = NULL, live_turn_generation = NULL WHERE id = ?1` | SEARCH bindings USING INDEX sqlite_autoindex_bindings_1 (id=?) |
| `project_decided` | `UPDATE bindings SET state = 'superseded' WHERE thread_id = ?1 AND state = 'active'` | SEARCH bindings USING INDEX bindings_one_active (thread_id=?) |
| `project_decided` | `INSERT INTO bindings (id, thread_id, native_session_id, resume_handle, state, parent_binding_id, branched_from_entry, created_ms) VALUES (?1, ?2, ?3, ?4, 'ac...` |  |
| `project_decided` | `DELETE FROM task_snapshot_pending WHERE thread_id=?1 AND seq<?2` | SEARCH task_snapshot_pending USING INDEX sqlite_autoindex_task_snapshot_pending_1 (thread_id=? AND seq<?) |
| `project_decided` | `SELECT item_id FROM timeline WHERE thread_id=?1 AND item_id GLOB 'task-snapshot:*' AND binding_id<>?2` | SEARCH timeline USING INDEX sqlite_autoindex_timeline_1 (thread_id=? AND item_id>? AND item_id<?) |
| `project_decided` | `UPDATE timeline SET binding_id=?3,on_path=1 WHERE thread_id=?1 AND item_id=?2` | SEARCH timeline USING INDEX sqlite_autoindex_timeline_1 (thread_id=? AND item_id=?) |
| `project_decided` | `DELETE FROM thread_finish WHERE thread_id = ?1` | SEARCH thread_finish USING INDEX sqlite_autoindex_thread_finish_1 (thread_id=?) |
| `project_decided` | `UPDATE thread_open SET state='dismissed' WHERE thread_id=?1 AND state='pending'` | SEARCH thread_open USING INDEX thread_open_one_pending (thread_id=?) |
| `project_decided` | `UPDATE thread_open SET state='dismissed' WHERE thread_id=?1 AND state='pending' AND json_extract(pending_json,'$.binding_id')=?2` | SEARCH thread_open USING INDEX thread_open_one_pending (thread_id=?) |
| `project_decided` | `UPDATE bindings SET state = 'lost', live_turn_id = NULL, live_turn_generation = NULL WHERE id = ?1` | SEARCH bindings USING INDEX sqlite_autoindex_bindings_1 (id=?) |
| `project_decided` | `INSERT INTO accepted_effects(id,thread_id,payload,is_prompt,created_ms) VALUES (?1,?2,?3,?4,?5)` |  |
| `project_decided` | `DELETE FROM thread_finish WHERE thread_id=?1` | SEARCH thread_finish USING INDEX sqlite_autoindex_thread_finish_1 (thread_id=?) |
| `project_decided` | `UPDATE thread_open SET state='dismissed' WHERE thread_id=?1 AND state='pending'` | SEARCH thread_open USING INDEX thread_open_one_pending (thread_id=?) |
| `project_decided` | `UPDATE threads SET state=CASE WHEN state='draft' THEN 'active' ELSE state END, needs_attention=0, attention_reason=NULL WHERE id=?1` | SEARCH threads USING INDEX sqlite_autoindex_threads_1 (id=?) |
| `project_decided` | `UPDATE thread_forge SET snoozed_until_ms=NULL WHERE thread_id=?1` | SEARCH thread_forge USING INDEX sqlite_autoindex_thread_forge_1 (thread_id=?) |
| `project_decided` | `DELETE FROM accepted_effects WHERE id=?1` | SEARCH accepted_effects USING INDEX sqlite_autoindex_accepted_effects_1 (id=?) |
| `project_decided` | `UPDATE accepted_effects SET held=1 WHERE thread_id=?1 AND held=0` | SEARCH accepted_effects USING INDEX accepted_effects_pending (thread_id=?) |
| `project_decided` | `UPDATE operations SET held=1 WHERE thread_id=?1 AND state='pending' AND turn_id IS NOT NULL AND held=0` | SEARCH operations USING INDEX operations_thread_pending (thread_id=? AND held=?) |
| `project_decided` | `UPDATE accepted_effects SET held=0 WHERE thread_id=?1 AND held=1` | SEARCH accepted_effects USING INDEX accepted_effects_held (thread_id=?) |
| `project_decided` | `UPDATE operations SET held=0 WHERE thread_id=?1 AND state='pending' AND held=1` | SEARCH operations USING INDEX operations_thread_pending (thread_id=? AND held=?) |
| `project_decided` | `DELETE FROM accepted_effects WHERE thread_id=?1 AND id=?2` | SEARCH accepted_effects USING INDEX sqlite_autoindex_accepted_effects_1 (id=?) |
| `project_decided` | `SELECT EXISTS(SELECT 1 FROM accepted_effects WHERE thread_id=?1 AND id=?2 AND held=1)` | SCAN CONSTANT ROW<br>SCALAR SUBQUERY 1<br>SEARCH accepted_effects USING INDEX sqlite_autoindex_accepted_effects_1 (id=?) |
| `project_decided` | `UPDATE thread_forge SET snoozed_until_ms = NULL WHERE thread_id = ?1` | SEARCH thread_forge USING INDEX sqlite_autoindex_thread_forge_1 (thread_id=?) |
| `project_decided` | `SELECT 1 FROM turns WHERE id = ?1` | SEARCH turns USING COVERING INDEX sqlite_autoindex_turns_1 (id=?) |
| `project_decided` | `DELETE FROM thread_finish WHERE thread_id = ?1` | SEARCH thread_finish USING INDEX sqlite_autoindex_thread_finish_1 (thread_id=?) |
| `project_decided` | `UPDATE thread_open SET state='dismissed' WHERE thread_id=?1 AND state='pending'` | SEARCH thread_open USING INDEX thread_open_one_pending (thread_id=?) |
| `project_decided` | `INSERT INTO turns (id, thread_id, binding_id, text, delivery, state, created_ms, context_source) VALUES (?1, ?2, ?3, ?4, ?5, 'pending', ?6, ?7)` |  |
| `project_decided` | `UPDATE threads SET needs_attention = 0, attention_reason = NULL WHERE id = ?1` | SEARCH threads USING INDEX sqlite_autoindex_threads_1 (id=?) |
| `project_decided` | `UPDATE threads SET state = 'active' WHERE id = ?1 AND state = 'draft'` | SEARCH threads USING INDEX sqlite_autoindex_threads_1 (id=?) |
| `project_decided` | `UPDATE timeline SET binding_id=?3 WHERE thread_id=?1 AND item_id=?2 AND binding_id=''` | SEARCH timeline USING INDEX sqlite_autoindex_timeline_1 (thread_id=? AND item_id=?) |
| `project_decided` | `DELETE FROM thread_finish WHERE thread_id = ?1` | SEARCH thread_finish USING INDEX sqlite_autoindex_thread_finish_1 (thread_id=?) |
| `project_decided` | `UPDATE thread_open SET state='dismissed' WHERE thread_id=?1 AND state='pending'` | SEARCH thread_open USING INDEX thread_open_one_pending (thread_id=?) |
| `project_decided` | `UPDATE turns SET state = 'failed', error = ?2 WHERE id = ?1` | SEARCH turns USING INDEX sqlite_autoindex_turns_1 (id=?) |
| `project_decided` | `UPDATE bindings SET live_turn_id = NULL, live_turn_generation = NULL WHERE thread_id = ?1 AND live_turn_id = ?2` | SEARCH bindings USING INDEX bindings_thread (thread_id=?) |
| `project_decided` | `DELETE FROM submitted_references WHERE turn_id = ?1` | SEARCH submitted_references USING INDEX submitted_references_turn (turn_id=?) |
| `project_decided` | `UPDATE turns SET state = 'unknown' WHERE id = ?1 AND state IN ('pending', 'sent') AND reached_agent = 0` | SEARCH turns USING INDEX sqlite_autoindex_turns_1 (id=?) |
| `project_decided` | `DELETE FROM submitted_references WHERE turn_id = ?1` | SEARCH submitted_references USING INDEX submitted_references_turn (turn_id=?) |
| `project_decided` | `SELECT id FROM bindings WHERE thread_id=?1 AND state='active'` | SEARCH bindings USING INDEX bindings_one_active (thread_id=?) |
| `project_decided` | `INSERT INTO input_requests (binding_id, request_id, thread_id, process_generation, title, prompt, state, created_ms, turn_id) VALUES (?1, ?2, ?3, ?4, ?5, ?6,...` | SCALAR SUBQUERY 1<br>SEARCH bindings USING INDEX sqlite_autoindex_bindings_1 (id=?) |
| `project_decided` | `UPDATE input_requests SET state = 'answered', answer = ?3 WHERE binding_id = ?1 AND request_id = ?2 AND state IN ('live', 'answered')` | SEARCH input_requests USING INDEX sqlite_autoindex_input_requests_1 (binding_id=? AND request_id=?) |
| `project_decided` | `UPDATE thread_open SET state='dismissed' WHERE thread_id=?1 AND state='pending' AND json_extract(pending_json,'$.binding_id')=?2 AND (?3 IS NULL OR json_extr...` | SEARCH thread_open USING INDEX thread_open_one_pending (thread_id=?) |
| `project_decided` | `SELECT request_id FROM input_requests WHERE binding_id = ?1 AND state = 'live' AND (?2 IS NULL OR process_generation IS ?2)` | SEARCH input_requests USING INDEX sqlite_autoindex_input_requests_1 (binding_id=?) |
| `project_decided` | `UPDATE input_requests SET state = 'expired' WHERE binding_id = ?1 AND request_id = ?2` | SEARCH input_requests USING INDEX sqlite_autoindex_input_requests_1 (binding_id=? AND request_id=?) |
| `project_decided` | `UPDATE threads SET needs_attention = 1, unread = 1, attention_reason = ?2 WHERE id = ?1` | SEARCH threads USING INDEX sqlite_autoindex_threads_1 (id=?) |
| `project_decided` | `UPDATE threads SET needs_attention = 0, attention_reason = NULL WHERE id = ?1` | SEARCH threads USING INDEX sqlite_autoindex_threads_1 (id=?) |
| `project_observed` | `DELETE FROM thread_finish WHERE thread_id = ?1 AND binding_id = ?2 AND (?3 IS NULL OR generation = ?3)` | SEARCH thread_finish USING INDEX sqlite_autoindex_thread_finish_1 (thread_id=?) |
| `project_observed` | `UPDATE thread_open SET state='dismissed' WHERE thread_id=?1 AND state='pending' AND json_extract(pending_json,'$.binding_id')=?2 AND (?3 IS NULL OR json_extr...` | SEARCH thread_open USING INDEX thread_open_one_pending (thread_id=?) |
| `project_observed` | `UPDATE bindings SET leaf_id = ?2, leaf_seq = ?3 WHERE id = ?1` | SEARCH bindings USING INDEX sqlite_autoindex_bindings_1 (id=?) |
| `project_observed` | `INSERT INTO input_requests (binding_id, request_id, thread_id, process_generation, title, prompt, state, created_ms, turn_id) VALUES (?1, ?2, ?3, ?4, ?5, ?6,...` | SCALAR SUBQUERY 1<br>SEARCH bindings USING INDEX sqlite_autoindex_bindings_1 (id=?) |
| `project_observed` | `UPDATE input_requests SET state = 'answered' WHERE binding_id = ?1 AND request_id = ?2 AND state = 'live'` | SEARCH input_requests USING INDEX sqlite_autoindex_input_requests_1 (binding_id=? AND request_id=?) |
| `project_observed` | `UPDATE input_requests SET state = 'cancelled' WHERE binding_id = ?1 AND request_id = ?2 AND state = 'live'` | SEARCH input_requests USING INDEX sqlite_autoindex_input_requests_1 (binding_id=? AND request_id=?) |
| `project_observed` | `UPDATE bindings SET live_turn_id = ?2, live_turn_generation = ?3 WHERE id = ?1 AND (live_turn_id IS NOT ?2 OR live_turn_generation IS NOT ?3)` | SEARCH bindings USING INDEX sqlite_autoindex_bindings_1 (id=?) |
| `project_observed` | `UPDATE bindings SET live_turn_id = NULL, live_turn_generation = NULL WHERE id = ?1 AND live_turn_id IS ?2 AND live_turn_generation IS ?3 AND live_turn_id IS ...` | SEARCH bindings USING INDEX sqlite_autoindex_bindings_1 (id=?) |
| `project_observed` | `UPDATE threads SET unread = 1 WHERE id = ?1` | SEARCH threads USING INDEX sqlite_autoindex_threads_1 (id=?) |
| `project_turn_end` | `UPDATE turns SET state = ?2, error = ?3 WHERE id = ?1` | SEARCH turns USING INDEX sqlite_autoindex_turns_1 (id=?) |
| `project_entry` | `UPDATE threads SET state = 'active' WHERE id = ?1 AND state = 'draft'` | SEARCH threads USING INDEX sqlite_autoindex_threads_1 (id=?) |
| `project_entry` | `SELECT effort, turn_id FROM entries WHERE binding_id = ?1 AND entry_id = ?2` | SEARCH entries USING INDEX sqlite_autoindex_entries_1 (binding_id=? AND entry_id=?) |
| `project_entry` | `INSERT INTO entries (binding_id, entry_id, thread_id, parent_id, kind, text, ord, on_path, effort, turn_id) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, 0, ?8, ?9) ON...` |  |
| `project_entry` | `UPDATE entries SET on_path = ?3 WHERE binding_id = ?1 AND entry_id = ?2` | SEARCH entries USING INDEX sqlite_autoindex_entries_1 (binding_id=? AND entry_id=?) |
| `project_entry` | `UPDATE turns SET user_entry_id = ?2 WHERE id = ?1` | SEARCH turns USING INDEX sqlite_autoindex_turns_1 (id=?) |
| `project_entry` | `UPDATE timeline SET entry_id = ?3, on_path = ?4, ord = CASE WHEN json_extract(body, '$.delivery') != 'prompt' THEN ?5 ELSE ord END, created_ms = CASE WHEN js...` | SEARCH timeline USING INDEX sqlite_autoindex_timeline_1 (thread_id=? AND item_id=?) |
| `project_entry` | `INSERT INTO tool_calls (binding_id, call_id, item_id) VALUES (?1, ?2, ?3) ON CONFLICT (binding_id, call_id) DO UPDATE SET item_id = excluded.item_id` |  |
| `project_entry` | `UPDATE threads SET preview = ?2 WHERE id = ?1` | SEARCH threads USING INDEX sqlite_autoindex_threads_1 (id=?) |
| `binding_is_current` | `SELECT 1 FROM bindings WHERE id = ?1 AND state = 'active'` | SEARCH bindings USING INDEX sqlite_autoindex_bindings_1 (id=?) |
| `entry_on_path` | `SELECT leaf_id FROM bindings WHERE id = ?1` | SEARCH bindings USING INDEX sqlite_autoindex_bindings_1 (id=?) |
| `parent_map` | `SELECT entry_id, parent_id FROM entries WHERE binding_id = ?1` | SEARCH entries USING INDEX entries_order (binding_id=?) |
| `refresh_path` | `SELECT leaf_id, leaf_seq FROM bindings WHERE id = ?1` | SEARCH bindings USING INDEX sqlite_autoindex_bindings_1 (id=?) |
| `refresh_path` | `SELECT entry_id FROM entries WHERE binding_id = ?1 AND ord > ?2` | SEARCH entries USING INDEX entries_order (binding_id=? AND ord>?) |
| `refresh_path` | `SELECT entry_id, on_path FROM entries WHERE binding_id = ?1` | SEARCH entries USING INDEX entries_order (binding_id=?) |
| `refresh_path` | `UPDATE entries SET on_path = ?3 WHERE binding_id = ?1 AND entry_id = ?2` | SEARCH entries USING INDEX sqlite_autoindex_entries_1 (binding_id=? AND entry_id=?) |
| `refresh_path` | `SELECT item_id FROM timeline WHERE binding_id = ?1 AND entry_id = ?2` | SEARCH timeline USING INDEX timeline_binding (binding_id=?) |
| `refresh_path` | `UPDATE timeline SET on_path = ?3 WHERE thread_id = ?1 AND item_id = ?2` | SEARCH timeline USING INDEX sqlite_autoindex_timeline_1 (thread_id=? AND item_id=?) |
| `attach_tool_result` | `SELECT item_id FROM tool_calls WHERE binding_id = ?1 AND call_id = ?2` | SEARCH tool_calls USING INDEX sqlite_autoindex_tool_calls_1 (binding_id=? AND call_id=?) |
| `matching_prompt` | `SELECT id, text, delivery FROM turns WHERE binding_id = ?1 AND user_entry_id IS NULL AND (reached_agent = 1 OR state IN ('pending', 'sent', 'unknown')) ORDER...` | SEARCH turns USING INDEX turns_binding (binding_id=?) |
| `confirm_turn` | `SELECT 1 FROM turns WHERE id = ?1 AND state = 'unknown'` | SEARCH turns USING INDEX sqlite_autoindex_turns_1 (id=?) |
| `confirm_turn` | `UPDATE turns SET state = CASE WHEN state IN ('pending', 'unknown') THEN 'sent' ELSE state END, reached_agent = 1 WHERE id = ?1 AND (state IN ('pending', 'unk...` | SEARCH turns USING INDEX sqlite_autoindex_turns_1 (id=?) |
| `CLEAR_RESOLVED_UNKNOWN_ATTENTION` | `UPDATE threads SET needs_attention = 0, attention_reason = NULL WHERE id = ?1 AND needs_attention = 1 AND attention_reason IN (?2, ?3) AND NOT EXISTS (SELECT...` | SEARCH threads USING INDEX sqlite_autoindex_threads_1 (id=?)<br>SCALAR SUBQUERY 1<br>SEARCH turns USING COVERING INDEX turns_thread_unknown (thread_id=?) |
| `refresh_input` | `SELECT title, prompt, state, answer, created_ms, turn_id FROM input_requests WHERE binding_id = ?1 AND request_id = ?2` | SEARCH input_requests USING INDEX sqlite_autoindex_input_requests_1 (binding_id=? AND request_id=?) |
| `PENDING_SNAPSHOT_EVENTS` | `SELECT p.seq,e.created_ms,e.payload FROM task_snapshot_pending p JOIN events e ON e.seq=p.seq WHERE p.thread_id=?1 AND p.seq<?2 ORDER BY p.seq` | SEARCH p USING COVERING INDEX sqlite_autoindex_task_snapshot_pending_1 (thread_id=? AND seq<?)<br>SEARCH e USING INTEGER PRIMARY KEY (rowid=?) |
| `insert_item` | `INSERT INTO timeline (thread_id, item_id, ord, created_ms, turn_id, binding_id, entry_id, on_path, body, effort) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ...` |  |
| `update_body` | `UPDATE timeline SET body = ?3, turn_id = coalesce(?4, turn_id) WHERE thread_id = ?1 AND item_id = ?2` | SEARCH timeline USING INDEX sqlite_autoindex_timeline_1 (thread_id=? AND item_id=?) |
| `load_item` | `SELECT item_id, created_ms, turn_id, body, binding_id, entry_id, on_path, effort FROM timeline WHERE thread_id = ?1 AND item_id = ?2` | SEARCH timeline USING INDEX sqlite_autoindex_timeline_1 (thread_id=? AND item_id=?) |
| `require_binding_of` | `SELECT 1 FROM threads WHERE id = ?1 AND deleted_ms IS NULL` | SEARCH threads USING INDEX sqlite_autoindex_threads_1 (id=?) |
| `require_binding_of` | `SELECT thread_id FROM bindings WHERE id = ?1` | SEARCH bindings USING INDEX sqlite_autoindex_bindings_1 (id=?) |
| `touch` | `UPDATE threads SET last_activity_ms = max(last_activity_ms, ?2) WHERE id = ?1` | SEARCH threads USING INDEX sqlite_autoindex_threads_1 (id=?) |

#### `noli-core/src/receipts.rs`

| Site | Statement | Plan |
| --- | --- | --- |
| `receipt_begin` | `INSERT INTO rpc_receipts (command_id, fingerprint, created_ms) VALUES (?1, ?2, ?3) ON CONFLICT (command_id) DO NOTHING` |  |
| `receipt_finish` | `UPDATE rpc_receipts SET finished = 1, succeeded = ?2, outcome = ?3, finished_ms = ?4 WHERE command_id = ?1 AND finished = 0` | SEARCH rpc_receipts USING INDEX sqlite_autoindex_rpc_receipts_1 (command_id=?) |
| `finish_running_receipts` | `UPDATE rpc_receipts SET finished = 1, succeeded = 0, outcome = ?1, finished_ms = ?2 WHERE finished = 0` | **SCAN rpc_receipts**<br>*Allowed:* startup: receipts left running by a crash |
| `expire_receipt_results` | `UPDATE rpc_receipts SET outcome = NULL WHERE outcome IS NOT NULL AND finished_ms < ?1` | SEARCH rpc_receipts USING INDEX rpc_receipts_results (finished_ms<?) |
| `load` | `SELECT fingerprint, finished, succeeded, outcome FROM rpc_receipts WHERE command_id = ?1` | SEARCH rpc_receipts USING INDEX sqlite_autoindex_rpc_receipts_1 (command_id=?) |

#### `noli-core/src/runtime_state.rs`

| Site | Statement | Plan |
| --- | --- | --- |
| `project_relocation` | `SELECT id, resume_handle FROM bindings` | **SCAN bindings**<br>*Allowed:* runtime-state relocation, a rare user action that rewrites every handle |
| `project_relocation` | `UPDATE bindings SET resume_handle = ?2 WHERE id = ?1` | SEARCH bindings USING INDEX sqlite_autoindex_bindings_1 (id=?) |
| `project_relocation` | `SELECT id, payload FROM operations WHERE state IN ('pending', 'dispatch_started') AND kind = 'resume'` | SEARCH operations USING INDEX operations_open (state=?) |
| `project_relocation` | `UPDATE operations SET payload = ?2 WHERE id = ?1` | SEARCH operations USING INDEX sqlite_autoindex_operations_1 (id=?) |
| `project_relocation` | `SELECT settings FROM app_settings WHERE id = 1` | SEARCH app_settings USING INTEGER PRIMARY KEY (rowid=?) |
| `project_relocation` | `UPDATE app_settings SET settings = ?1 WHERE id = 1` | SEARCH app_settings USING INTEGER PRIMARY KEY (rowid=?) |
| `profile_bindings` | `SELECT b.id, b.thread_id, b.native_session_id, b.resume_handle FROM bindings b JOIN threads t ON t.id = b.thread_id WHERE COALESCE(t.profile, 'default') = ?1...` | **SCAN b USING INDEX sqlite_autoindex_bindings_1**<br>SEARCH t USING INDEX sqlite_autoindex_threads_1 (id=?)<br>*Allowed:* native profile import preview and apply, an administrative action |
| `project_profile_import` | `SELECT settings FROM app_settings WHERE id = 1` | SEARCH app_settings USING INTEGER PRIMARY KEY (rowid=?) |
| `project_profile_import` | `INSERT INTO app_settings(id, settings) VALUES (1, ?1) ON CONFLICT(id) DO UPDATE SET settings = excluded.settings` |  |
| `project_profile_import` | `UPDATE bindings SET resume_handle = ?2 WHERE id = ?1` | SEARCH bindings USING INDEX sqlite_autoindex_bindings_1 (id=?) |
| `project_profile_import` | `SELECT id,payload FROM operations WHERE binding_id = ?1 AND state IN ('pending','dispatch_started') AND kind = 'resume'` | SEARCH operations USING INDEX operations_open (state=?) |
| `project_profile_import` | `UPDATE operations SET payload = ?2 WHERE id = ?1` | SEARCH operations USING INDEX sqlite_autoindex_operations_1 (id=?) |

#### `noli-core/src/store.rs`

| Site | Statement | Plan |
| --- | --- | --- |
| `prune_journal_older_than` | `SELECT max(position) FROM journal WHERE created_ms < ?1` | SEARCH journal |
| `list_projects` | `SELECT id FROM projects ORDER BY name, id` | **SCAN projects**<br>**USE TEMP B-TREE FOR ORDER BY**<br>*Allowed:* configured projects (tens) |
| `project_by_path` | `SELECT id FROM projects WHERE path = ?1` | SEARCH projects USING INDEX sqlite_autoindex_projects_2 (path=?) |
| `list_threads` | `SELECT id FROM threads WHERE state <> 'archived' AND deleted_ms IS NULL ORDER BY last_activity_ms DESC, id` | **SCAN threads USING INDEX threads_live_activity**<br>*Allowed:* reads exactly the live threads, in order; measured |
| `thread_deleted` | `SELECT deleted_ms IS NOT NULL FROM threads WHERE id = ?1` | SEARCH threads USING INDEX sqlite_autoindex_threads_1 (id=?) |
| `thread_archived` | `SELECT state = 'archived' FROM threads WHERE id = ?1 AND deleted_ms IS NULL` | SEARCH threads USING INDEX sqlite_autoindex_threads_1 (id=?) |
| `has_pending_prompt_operation` | `SELECT EXISTS(SELECT 1 FROM operations WHERE thread_id = ?1 AND kind = 'send' AND state IN ('pending', 'dispatch_started'))` | SCAN CONSTANT ROW<br>SCALAR SUBQUERY 1<br>SEARCH operations USING INDEX operations_thread_state (thread_id=? AND state=?) |
| `turn_marks` | `SELECT item_id, substr(json_extract(body, '$.text'), 1, ?6) FROM timeline WHERE thread_id = ?1 AND json_extract(body, '$.kind') = 'prompt' AND on_path = 1 AN...` | SEARCH timeline USING INDEX timeline_prompts (thread_id=? AND ord<?) |
| `entries` | `SELECT entry_id, parent_id, kind, text, on_path FROM entries WHERE binding_id = ?1 ORDER BY ord` | SEARCH entries USING INDEX entries_order (binding_id=?) |
| `recent_entries` | `SELECT entry_id FROM entries WHERE binding_id = ?1 ORDER BY ord DESC LIMIT ?2` | SEARCH entries USING INDEX entries_order (binding_id=?) |
| `list_archived_threads` | `SELECT t.id, coalesce(f.archived_ms, 0) AS archived FROM threads t LEFT JOIN thread_forge f ON f.thread_id = t.id WHERE t.state = 'archived' AND t.deleted_ms...` | **SCAN t**<br>SEARCH f USING INDEX sqlite_autoindex_thread_forge_1 (thread_id=?) LEFT-JOIN<br>**USE TEMP B-TREE FOR ORDER BY**<br>*Allowed:* archive page, a user-opened view; the order key spans a left join; measured |
| `last_generation` | `SELECT coalesce(max(process_generation), 0) FROM events WHERE thread_id = ?1` | SEARCH events USING COVERING INDEX events_thread_process_generation (thread_id=?) |
| `live_input` | `SELECT binding_id, process_generation, prompt FROM input_requests WHERE thread_id = ?1 AND request_id = ?2 AND state = 'live'` | SEARCH input_requests USING INDEX input_requests_live_thread (thread_id=?) |
| `has_live_inputs` | `SELECT 1 FROM input_requests WHERE thread_id = ?1 AND state = 'live' LIMIT 1` | SEARCH input_requests USING COVERING INDEX input_requests_live_thread (thread_id=?) |
| `column_result` | `SELECT state FROM turns WHERE thread_id = ?1 AND delivery = 'prompt' ORDER BY created_ms DESC, rowid DESC LIMIT 1` | SEARCH turns USING INDEX turns_thread_delivery_created (thread_id=? AND delivery=?) |
| `has_turns` | `SELECT 1 FROM turns WHERE thread_id = ?1 LIMIT 1` | SEARCH turns USING COVERING INDEX turns_thread_created (thread_id=?) |
| `open_turns` | `SELECT id FROM turns WHERE thread_id = ?1 AND delivery = 'prompt' AND state = 'sent' ORDER BY created_ms, rowid` | SEARCH turns USING INDEX turns_thread_delivery_created (thread_id=? AND delivery=?) |
| `has_accepted_prompt` | `SELECT EXISTS(SELECT 1 FROM accepted_effects WHERE thread_id=?1 AND is_prompt=1)` | SCAN CONSTANT ROW<br>SCALAR SUBQUERY 1<br>SEARCH accepted_effects USING INDEX accepted_effects_pending (thread_id=?) |
| `has_dispatchable_accepted_prompt` | `SELECT EXISTS(SELECT 1 FROM accepted_effects WHERE thread_id=?1 AND is_prompt=1 AND held=0) AND NOT EXISTS(SELECT 1 FROM accepted_effects WHERE thread_id=?1 ...` | SCAN CONSTANT ROW<br>SCALAR SUBQUERY 1<br>SEARCH accepted_effects USING INDEX accepted_effects_pending (thread_id=?)<br>SCALAR SUBQUERY 2<br>SEARCH accepted_effects USING COVERING INDEX accepted_effects_held (thread_id=?)<br>SCALAR SUBQUERY 3<br>SEARCH operations USING COVERING INDEX operations_thread_pending (thread_id=? AND held=?) |
| `next_accepted_effect` | `SELECT id,payload FROM accepted_effects WHERE thread_id=?1 AND NOT EXISTS(SELECT 1 FROM accepted_effects h WHERE h.thread_id=?1 AND h.held=1) AND NOT EXISTS(...` | SEARCH accepted_effects USING INDEX accepted_effects_pending (thread_id=?)<br>SCALAR SUBQUERY 1<br>SEARCH h USING COVERING INDEX accepted_effects_held (thread_id=?)<br>SCALAR SUBQUERY 2<br>SEARCH o USING COVERING INDEX operations_thread_pending (thread_id=? AND held=?) |
| `accepted_effect_held` | `SELECT EXISTS(SELECT 1 FROM accepted_effects WHERE thread_id=?1 AND id=?2 AND held=1)` | SCAN CONSTANT ROW<br>SCALAR SUBQUERY 1<br>SEARCH accepted_effects USING INDEX sqlite_autoindex_accepted_effects_1 (id=?) |
| `cancel_pending_turn` | `SELECT EXISTS(SELECT 1 FROM accepted_effects WHERE thread_id=?1 AND id=?2 AND is_prompt=1)` | SCAN CONSTANT ROW<br>SCALAR SUBQUERY 1<br>SEARCH accepted_effects USING INDEX sqlite_autoindex_accepted_effects_1 (id=?) |
| `cancel_pending_turn` | `SELECT EXISTS(SELECT 1 FROM accepted_effects WHERE thread_id=?1 AND held=1) OR EXISTS(SELECT 1 FROM operations WHERE thread_id=?1 AND state='pending' AND hel...` | SCAN CONSTANT ROW<br>SCALAR SUBQUERY 1<br>SEARCH accepted_effects USING COVERING INDEX accepted_effects_held (thread_id=?)<br>SCALAR SUBQUERY 2<br>SEARCH operations USING COVERING INDEX operations_thread_pending (thread_id=? AND held=?) |
| `cancel_pending_turn` | `SELECT EXISTS(SELECT 1 FROM operations WHERE thread_id=?1 AND turn_id=?2 AND state='succeeded') OR EXISTS(SELECT 1 FROM turns WHERE thread_id=?1 AND id=?2 AN...` | SCAN CONSTANT ROW<br>SCALAR SUBQUERY 1<br>SEARCH operations USING INDEX operations_thread_state (thread_id=? AND state=?)<br>SCALAR SUBQUERY 2<br>SEARCH turns USING INDEX sqlite_autoindex_turns_1 (id=?) |
| `turns_reached_agent` | `SELECT 1 FROM turns WHERE id = ?1 AND thread_id = ?2 AND reached_agent = 1` | SEARCH turns USING INDEX sqlite_autoindex_turns_1 (id=?) |
| `accepted_effects` | `SELECT id,payload FROM accepted_effects WHERE thread_id=?1 ORDER BY created_ms,rowid` | SEARCH accepted_effects USING INDEX accepted_effects_pending (thread_id=?) |
| `pending_operations` | `SELECT id FROM operations WHERE thread_id = ?1 AND state = 'pending' AND held=0 ORDER BY created_ms, rowid` | SEARCH operations USING INDEX operations_thread_pending (thread_id=? AND held=?) |
| `apply_at_head` | `SELECT deleted_ms IS NOT NULL FROM threads WHERE id = ?1` | SEARCH threads USING INDEX sqlite_autoindex_threads_1 (id=?) |
| `apply_at_head` | `SELECT thread_id FROM command_receipts WHERE command_id = ?1` | SEARCH command_receipts USING INDEX sqlite_autoindex_command_receipts_1 (command_id=?) |
| `apply_at_head` | `SELECT id FROM operations WHERE command_id = ?1 ORDER BY rowid` | SEARCH operations USING INDEX operations_command (command_id=?) |
| `apply_at_head` | `INSERT INTO command_receipts (command_id, thread_id, created_ms) VALUES (?1, ?2, ?3)` |  |
| `apply_at_head` | `INSERT INTO operations (id, thread_id, binding_id, process_generation, turn_id, command_id, kind, payload, idempotent, state, created_ms, updated_ms) VALUES ...` |  |
| `has_queued_input_after_effect` | `SELECT EXISTS(SELECT 1 FROM queued_message_identities q JOIN message_queues m ON m.thread_id=q.thread_id WHERE q.thread_id=?1 AND q.accepted_seq > (SELECT se...` | SCAN CONSTANT ROW<br>SCALAR SUBQUERY 3<br>SEARCH m USING INDEX sqlite_autoindex_message_queues_1 (thread_id=?)<br>SEARCH q USING INDEX queued_message_identities_thread (thread_id=? AND accepted_seq>?)<br>SCALAR SUBQUERY 1<br>SEARCH events USING INDEX events_effect_identity (<expr>=?)<br>SCAN item EXISTS VIRTUAL TABLE INDEX 3: |
| `latest_user_directive` | `SELECT id,coalesce(context_source,text) FROM turns WHERE rowid=(SELECT max(rowid) FROM turns WHERE thread_id=?1 AND binding_id=?2) AND delivery!='follow_up' ...` | SEARCH turns USING INTEGER PRIMARY KEY (rowid=?)<br>SCALAR SUBQUERY 1<br>SEARCH turns USING INDEX turns_thread_created (thread_id=?) |
| `thread_open_request` | `SELECT pending_json,state,created_thread_id FROM thread_open WHERE thread_id=?1 AND request_id=?2` | SEARCH thread_open USING INDEX sqlite_autoindex_thread_open_1 (thread_id=? AND request_id=?) |
| `create_thread_from_request` | `SELECT pending_json,state,created_thread_id FROM thread_open WHERE thread_id=?1 AND request_id=?2` | SEARCH thread_open USING INDEX sqlite_autoindex_thread_open_1 (thread_id=? AND request_id=?) |
| `thread_open_initials` | `SELECT o.created_thread_id,json_extract(o.pending_json,'$.problem') FROM thread_open o JOIN threads t ON t.id=o.created_thread_id WHERE o.state='created' AND...` | **SCAN o USING INDEX thread_open_created**<br>CORRELATED SCALAR SUBQUERY 1<br>SEARCH turns USING COVERING INDEX turns_thread_created (thread_id=?)<br>SEARCH t USING INDEX sqlite_autoindex_threads_1 (id=?)<br>*Allowed:* children created by thread_open, each checked with one turns seek; measured |
| `mark_dispatch_started` | `SELECT held FROM operations WHERE id=?1` | SEARCH operations USING INDEX sqlite_autoindex_operations_1 (id=?) |
| `recover` | `SELECT id FROM operations WHERE state IN ('pending', 'dispatch_started') ORDER BY created_ms, rowid` | SEARCH operations USING INDEX operations_open (state=?)<br>**USE TEMP B-TREE FOR ORDER BY**<br>*Allowed:* startup recovery; sorts open operations only (operations_open) |
| `recover` | `SELECT DISTINCT thread_id FROM accepted_effects WHERE is_prompt=1 AND held=0` | **SCAN accepted_effects USING INDEX accepted_effects_pending**<br>*Allowed:* startup recovery of the pending effect set |
| `recover` | `SELECT q.thread_id FROM message_queues q JOIN threads t ON t.id = q.thread_id WHERE t.deleted_ms IS NULL AND json_array_length(q.state, '$.items') > 0 AND js...` | **SCAN q USING INDEX sqlite_autoindex_message_queues_1**<br>SEARCH t USING INDEX sqlite_autoindex_threads_1 (id=?)<br>*Allowed:* startup recovery; one row per thread with a queue |
| `recover` | `SELECT thread_id, request_id FROM thread_finish ORDER BY thread_id` | **SCAN thread_finish USING INDEX sqlite_autoindex_thread_finish_1**<br>*Allowed:* startup recovery of pending finish requests |
| `recover` | `SELECT thread_id,request_id FROM thread_open WHERE state='pending'` | **SCAN thread_open USING INDEX thread_open_one_pending**<br>*Allowed:* startup recovery of the pending open set |
| `recover` | `UPDATE operations SET process_generation=NULL, updated_ms=?2 WHERE id=?1` | SEARCH operations USING INDEX sqlite_autoindex_operations_1 (id=?) |
| `recover` | `SELECT held FROM operations WHERE id=?1` | SEARCH operations USING INDEX sqlite_autoindex_operations_1 (id=?) |
| `recover` | `SELECT thread_id, id FROM turns WHERE state = 'sent' AND (delivery = 'prompt' OR user_entry_id IS NULL) AND EXISTS (SELECT 1 FROM threads WHERE threads.id = ...` | **SCAN turns**<br>SEARCH threads EXISTS USING INDEX sqlite_autoindex_threads_1 (id=?)<br>**USE TEMP B-TREE FOR ORDER BY**<br>*Allowed:* startup recovery, once per process |
| `recover` | `SELECT DISTINCT thread_id, binding_id FROM input_requests WHERE state = 'live'` | **SCAN input_requests USING INDEX input_requests_live_thread**<br>**USE TEMP B-TREE FOR DISTINCT**<br>*Allowed:* startup recovery of live input requests |
| `rebuild_projections` | `DELETE FROM accepted_effects` |  |
| `rebuild_projections` | `DELETE FROM queued_message_identities` | **SCAN queued_message_identities**<br>*Allowed:* projection rebuild |
| `rebuild_projections` | `DELETE FROM message_queues` | **SCAN message_queues**<br>*Allowed:* projection rebuild |
| `rebuild_projections` | `DELETE FROM thread_presentation` | **SCAN thread_presentation**<br>*Allowed:* projection rebuild |
| `rebuild_projections` | `DELETE FROM projects` | **SCAN projects**<br>SEARCH task_watch_allowlist USING COVERING INDEX sqlite_autoindex_task_watch_allowlist_1 (project_id=?)<br>*Allowed:* projection rebuild |
| `rebuild_projections` | `DELETE FROM threads` | **SCAN threads**<br>SEARCH queued_message_identities USING COVERING INDEX queued_message_identities_thread (thread_id=?)<br>SEARCH task_watches USING COVERING INDEX task_watches_thread_attempt (thread_id=?)<br>SEARCH message_queues USING COVERING INDEX sqlite_autoindex_message_queues_1 (thread_id=?)<br>SEARCH forge_proxy_routes USING COVERING INDEX sqlite_autoindex_forge_proxy_routes_1 (thread_id=?)<br>SEARCH thread_presentation USING COVERING INDEX sqlite_autoindex_thread_presentation_1 (thread_id=?)<br>*Allowed:* projection rebuild |
| `rebuild_projections` | `DELETE FROM bindings` |  |
| `rebuild_projections` | `DELETE FROM turns` |  |
| `rebuild_projections` | `DELETE FROM input_requests` |  |
| `rebuild_projections` | `DELETE FROM timeline` |  |
| `rebuild_projections` | `DELETE FROM tool_calls` |  |
| `rebuild_projections` | `DELETE FROM entries` |  |
| `rebuild_projections` | `DELETE FROM app_settings` |  |
| `rebuild_projections` | `DELETE FROM project_forge` |  |
| `rebuild_projections` | `DELETE FROM thread_forge` |  |
| `rebuild_projections` | `DELETE FROM change_links` |  |
| `rebuild_projections` | `DELETE FROM thread_finish` |  |
| `rebuild_projections` | `DELETE FROM thread_open` |  |
| `rebuild_projections` | `DELETE FROM task_snapshot_pending` |  |
| `load_project` | `SELECT name, path, is_git, default_branch FROM projects WHERE id = ?1` | SEARCH projects USING INDEX sqlite_autoindex_projects_1 (id=?) |
| `WORKTREE_CLEANUP_CANDIDATES` | `SELECT t.id, t.project_id, t.workspace_kind, t.workspace_path, t.workspace_branch, t.workspace_base, t.deleted_ms, max(t.created_ms, coalesce((SELECT max((SE...` | **SCAN t USING INDEX sqlite_autoindex_threads_1**<br>CORRELATED SCALAR SUBQUERY 4<br>SEARCH 9-ROW VALUES CLAUSE<br>CORRELATED SCALAR SUBQUERY 1<br>SEARCH e USING COVERING INDEX events_thread_kind (thread_id=? AND kind=?)<br>CORRELATED SCALAR SUBQUERY 5<br>SEARCH o USING COVERING INDEX operations_thread_state (thread_id=? AND state=?)<br>CORRELATED SCALAR SUBQUERY 6<br>SEARCH a USING COVERING INDEX accepted_effects_pending (thread_id=?)<br>CORRELATED SCALAR SUBQUERY 7<br>SEARCH r USING INDEX turns_thread_created (thread_id=?)<br>CORRELATED SCALAR SUBQUERY 8<br>SEARCH i USING COVERING INDEX input_requests_live_thread (thread_id=?)<br>CORRELATED SCALAR SUBQUERY 9<br>SEARCH f USING COVERING INDEX sqlite_autoindex_thread_finish_1 (thread_id=?)<br>*Allowed:* worktree cleanup visits every thread by design, each with index seeks (perf_tests); measured |
| `BATCHED_SUMMARIES` | `SELECT t.id, t.project_id, t.title, t.state, t.workspace_kind, t.workspace_path, t.workspace_branch, t.approval, t.model, t.thinking, t.created_ms, t.last_ac...` | SEARCH t USING INDEX sqlite_autoindex_threads_1 (id=?)<br>LIST SUBQUERY 8<br>SCAN json_each VIRTUAL TABLE INDEX 1:<br>SEARCH fin USING INDEX sqlite_autoindex_thread_finish_1 (thread_id=?) LEFT-JOIN<br>SEARCH tf USING INDEX sqlite_autoindex_thread_forge_1 (thread_id=?) LEFT-JOIN<br>CORRELATED SCALAR SUBQUERY 1<br>SEARCH r USING INDEX sqlite_autoindex_revisions_1 (aggregate=?)<br>CORRELATED SCALAR SUBQUERY 2<br>SEARCH b USING INDEX bindings_one_active (thread_id=?)<br>CORRELATED SCALAR SUBQUERY 3<br>SEARCH b USING INDEX bindings_thread (thread_id=?)<br>CORRELATED SCALAR SUBQUERY 4<br>SEARCH p USING INDEX sqlite_autoindex_thread_presentation_1 (thread_id=?)<br>CORRELATED SCALAR SUBQUERY 5<br>SEARCH o USING INDEX thread_open_one_pending (thread_id=?)<br>CORRELATED SCALAR SUBQUERY 6<br>SEARCH o USING INDEX thread_open_created (created_thread_id=?)<br>CORRELATED SCALAR SUBQUERY 7<br>SEARCH g USING INDEX sqlite_autoindex_thread_git_1 (thread_id=?) |
| `load_summary` | `SELECT project_id, title, state, workspace_kind, workspace_path, workspace_branch, approval, model, thinking, created_ms, last_activity_ms, unread, needs_att...` | SEARCH threads USING INDEX sqlite_autoindex_threads_1 (id=?) |
| `load_summary` | `SELECT request_id, action, binding_id, session_id, generation, requested_ms FROM thread_finish WHERE thread_id = ?1` | SEARCH thread_finish USING INDEX sqlite_autoindex_thread_finish_1 (thread_id=?) |
| `load_summary` | `SELECT pending_json FROM thread_open WHERE thread_id=?1 AND state='pending'` | SEARCH thread_open USING INDEX thread_open_one_pending (thread_id=?) |
| `load_summary` | `SELECT json_extract(pending_json,'$.problem') FROM thread_open WHERE state='created' AND created_thread_id=?1` | SEARCH thread_open USING INDEX thread_open_created (created_thread_id=?) |
| `load_presentation` | `SELECT state FROM thread_presentation WHERE thread_id = ?1` | SEARCH thread_presentation USING INDEX sqlite_autoindex_thread_presentation_1 (thread_id=?) |
| `thread_exists` | `SELECT 1 FROM threads WHERE id = ?1 AND deleted_ms IS NULL` | SEARCH threads USING INDEX sqlite_autoindex_threads_1 (id=?) |
| `CURRENT_BINDING` | `SELECT coalesce((SELECT id FROM bindings WHERE thread_id = ?1 AND state = 'active'), (SELECT id FROM bindings WHERE thread_id = ?1 ORDER BY rowid DESC LIMIT 1))` | SCAN CONSTANT ROW<br>SCALAR SUBQUERY 1<br>SEARCH bindings USING INDEX bindings_one_active (thread_id=?)<br>SCALAR SUBQUERY 2<br>SEARCH bindings USING INDEX bindings_thread (thread_id=?) |
| `history_page` | `SELECT item_id, created_ms, turn_id, body, binding_id, entry_id, on_path, effort, ord FROM timeline WHERE thread_id = ?1 AND on_path = 1 AND (binding_id = ?5...` | SEARCH timeline USING INDEX timeline_ord (thread_id=?) |
| `load_bindings` | `SELECT id, thread_id, native_session_id, resume_handle, state, parent_binding_id, branched_from_entry, created_ms FROM bindings WHERE thread_id = ?1 ORDER BY...` | SEARCH bindings USING INDEX bindings_thread (thread_id=?) |
| `load_bindings` | `SELECT id, thread_id, native_session_id, resume_handle, state, parent_binding_id, branched_from_entry, created_ms FROM bindings WHERE thread_id = ?1 AND stat...` | SEARCH bindings USING INDEX bindings_one_active (thread_id=?) |
| `load_bindings` | `SELECT id, thread_id, native_session_id, resume_handle, state, parent_binding_id, branched_from_entry, created_ms FROM bindings WHERE thread_id = ?1 ORDER BY...` | SEARCH bindings USING INDEX bindings_thread (thread_id=?) |
| `binding_is_active` | `SELECT state FROM bindings WHERE id = ?1` | SEARCH bindings USING INDEX sqlite_autoindex_bindings_1 (id=?) |
| `append_decided` | `INSERT INTO events (thread_id, kind, event_version, payload, decided_or_observed, command_id, created_ms) VALUES (?1, ?2, ?3, ?4, 'decided', ?5, ?6) RETURNIN...` | SEARCH task_snapshot_changes USING COVERING INDEX task_snapshot_changes_event (event_seq=?) |
| `append_observed` | `INSERT INTO events (thread_id, kind, event_version, payload, decided_or_observed, binding_id, process_generation, native_id, created_ms) VALUES (?1, ?2, ?3, ...` | SEARCH task_snapshot_changes USING COVERING INDEX task_snapshot_changes_event (event_seq=?) |
| `abandon` | `INSERT INTO events (thread_id, kind, event_version, payload, decided_or_observed, created_ms) VALUES (?1, ?2, ?3, ?4, 'decided', ?5) RETURNING seq` | SEARCH task_snapshot_changes USING COVERING INDEX task_snapshot_changes_event (event_seq=?) |
| `set_state` | `UPDATE operations SET state = ?2, error = ?3, updated_ms = ?4 WHERE id = ?1` | SEARCH operations USING INDEX sqlite_autoindex_operations_1 (id=?) |
| `load_operation` | `SELECT thread_id, binding_id, process_generation, turn_id, payload, idempotent, state, error FROM operations WHERE id = ?1` | SEARCH operations USING INDEX sqlite_autoindex_operations_1 (id=?) |
| `query_events` | `SELECT seq, thread_id, event_version, payload, decided_or_observed, binding_id, process_generation, command_id, created_ms FROM events WHERE thread_id = ?1 O...` | SEARCH events USING INDEX events_thread (thread_id=?) |
| `query_events` | `SELECT seq, thread_id, event_version, payload, decided_or_observed, binding_id, process_generation, command_id, created_ms FROM events ORDER BY seq` | **SCAN events**<br>*Allowed:* projection rebuild replays the whole log |

#### `noli-core/src/task_admission.rs`

| Site | Statement | Plan |
| --- | --- | --- |
| `SELECT` | `SELECT attempt_id,role,state,revision,created_ms,updated_ms FROM task_admissions` | **SCAN task_admissions**<br>*Allowed:* column prefix of `{SELECT} WHERE ...` |
| `load` | `SELECT attempt_id,role,state,revision,created_ms,updated_ms FROM task_admissions WHERE attempt_id=?1` | SEARCH task_admissions USING INDEX sqlite_autoindex_task_admissions_1 (attempt_id=?) |
| `continue_attempt_in` | `SELECT destination_attempt_id,continue_request_json FROM task_handoffs WHERE handoff_id=?1` | SEARCH task_handoffs USING INDEX sqlite_autoindex_task_handoffs_1 (handoff_id=?) |
| `continue_attempt_in` | `SELECT record_json FROM task_attempts WHERE attempt_id=?1` | SEARCH task_attempts USING INDEX sqlite_autoindex_task_attempts_1 (attempt_id=?) |
| `record_continue_in` | `UPDATE task_handoffs SET continue_request_json=?1 WHERE handoff_id=?2 AND destination_attempt_id=?3 AND source_attempt_id=?4 AND peer_machine_id=?5 AND conti...` | SEARCH task_handoffs USING INDEX sqlite_autoindex_task_handoffs_1 (handoff_id=?) |
| `reserve_in` | `SELECT association_json FROM task_admission_delegations WHERE attempt_id=?1` | SEARCH task_admission_delegations USING INDEX sqlite_autoindex_task_admission_delegations_1 (attempt_id=?) |
| `reserve_slot_in` | `SELECT task_key=?2 AND workspace_key=?3 AND role=?4 FROM task_admissions WHERE attempt_id=?1` | SEARCH task_admissions USING INDEX sqlite_autoindex_task_admissions_1 (attempt_id=?) |
| `reserve_slot_in` | `SELECT attempt_id FROM task_admissions WHERE task_key=?1 AND workspace_key=?2 AND role='writer' AND state IN ('reserved','active','stopping','recovery_requir...` | SEARCH task_admissions USING INDEX task_admissions_writer (task_key=? AND workspace_key=?) |
| `reserve_slot_in` | `INSERT INTO task_admissions(attempt_id,task_key,workspace_key,role,state,created_ms,updated_ms) VALUES(?1,?2,?3,?4,'reserved',?5,?5)` |  |
| `reserve_delegated_in` | `SELECT association_json,domain_id,controller_id,coordinator_id FROM task_admission_delegations WHERE attempt_id=?1` | SEARCH task_admission_delegations USING INDEX sqlite_autoindex_task_admission_delegations_1 (attempt_id=?) |
| `reserve_delegated_in` | `UPDATE task_admissions SET task_key=?2,workspace_key=?3,revision=revision+1,updated_ms=?4 WHERE attempt_id=?1 AND state='reserved'` | SEARCH task_admissions USING INDEX sqlite_autoindex_task_admissions_1 (attempt_id=?) |
| `reserve_delegated_in` | `INSERT INTO task_admission_delegations(attempt_id,association_json,domain_id,controller_id,coordinator_id) VALUES(?1,?2,?3,?4,?5)` |  |
| `confirm_delegated_stop_in` | `SELECT EXISTS(SELECT 1 FROM task_admission_delegations WHERE attempt_id=?1)` | SCAN CONSTANT ROW<br>SCALAR SUBQUERY 1<br>SEARCH task_admission_delegations USING COVERING INDEX sqlite_autoindex_task_admission_delegations_1 (attempt_id=?) |
| `transition_in` | `UPDATE task_admissions SET state=?1,revision=?2,updated_ms=?3 WHERE attempt_id=?4 AND revision=?5 AND state=?6 AND role=?7` | SEARCH task_admissions USING INDEX sqlite_autoindex_task_admissions_1 (attempt_id=?) |
| `task_admission_for_thread` | `SELECT attempt_id FROM task_attempts WHERE thread_id=?1` | SEARCH task_attempts USING INDEX sqlite_autoindex_task_attempts_2 (thread_id=?) |
| `task_attempt_history_page` | `SELECT record_json FROM task_attempts WHERE task_key=?1 AND attempt_id<?2 ORDER BY attempt_id DESC LIMIT 17` | SEARCH task_attempts USING INDEX task_attempt_issue_history (task_key=?)<br>**USE TEMP B-TREE FOR ORDER BY**<br>*Allowed:* one task's attempts; measured |
| `task_admission_recover` | `UPDATE task_admissions SET state='recovery_required',revision=revision+1,updated_ms=?1 WHERE state IN ('active','stopping') AND revision<9223372036854775807` | **SCAN task_admissions**<br>*Allowed:* startup recovery |
| `task_acceptance` | `SELECT record_json FROM task_acceptance_provenance WHERE attempt_id=?1` | SEARCH task_acceptance_provenance USING INDEX sqlite_autoindex_task_acceptance_provenance_1 (attempt_id=?) |
| `task_acceptance_record` | `INSERT INTO task_acceptance_provenance(attempt_id,admission_revision,record_json,observed_ms) VALUES(?1,?2,?3,?4) ON CONFLICT(attempt_id) DO UPDATE SET admis...` |  |
| `task_handoffs` | `SELECT record_json,peer_machine_id,peer_recorded FROM task_handoffs WHERE source_attempt_id=?1 OR destination_attempt_id=?1 ORDER BY created_ms,handoff_id LI...` | MULTI-INDEX OR<br>INDEX 1<br>SEARCH task_handoffs USING INDEX task_handoffs_source (source_attempt_id=?)<br>INDEX 2<br>SEARCH task_handoffs USING INDEX task_handoffs_destination (destination_attempt_id=?)<br>**USE TEMP B-TREE FOR ORDER BY**<br>*Allowed:* one attempt's handoffs |
| `task_handoff` | `SELECT record_json,peer_machine_id,peer_recorded FROM task_handoffs WHERE handoff_id=?1` | SEARCH task_handoffs USING INDEX sqlite_autoindex_task_handoffs_1 (handoff_id=?) |
| `task_handoff_acknowledge` | `UPDATE task_handoffs SET peer_recorded=1 WHERE handoff_id=?1 AND peer_machine_id=?2` | SEARCH task_handoffs USING INDEX sqlite_autoindex_task_handoffs_1 (handoff_id=?) |
| `record_handoff_in` | `SELECT grant_json FROM context_references WHERE reference_id=?1 AND issued=?2 AND revoked=0` | SEARCH context_references USING INDEX sqlite_autoindex_context_references_1 (reference_id=? AND issued=?) |
| `record_handoff_in` | `SELECT record_json,peer_machine_id FROM task_handoffs WHERE handoff_id=?1` | SEARCH task_handoffs USING INDEX sqlite_autoindex_task_handoffs_1 (handoff_id=?) |
| `record_handoff_in` | `SELECT count(*) FROM task_handoffs WHERE local_attempt_id=?1` | SEARCH task_handoffs USING COVERING INDEX task_handoffs_attempt (local_attempt_id=?) |
| `record_handoff_in` | `INSERT INTO task_handoffs(handoff_id,local_attempt_id,source_server,source_attempt_id,destination_server,destination_attempt_id,record_json,created_ms,peer_m...` |  |

#### `noli-core/src/task_coordination.rs`

| Site | Statement | Plan |
| --- | --- | --- |
| `load` | `SELECT record_json FROM task_coordination_domains WHERE domain_id=?1` | SEARCH task_coordination_domains USING INDEX sqlite_autoindex_task_coordination_domains_1 (domain_id=?) |
| `delegated` | `SELECT association_json,domain_id,controller_id,coordinator_id FROM task_admission_delegations WHERE attempt_id=?1` | SEARCH task_admission_delegations USING INDEX sqlite_autoindex_task_admission_delegations_1 (attempt_id=?) |
| `status_in` | `SELECT d.attempt_id FROM task_admission_delegations d JOIN task_admissions a USING(attempt_id) WHERE d.domain_id=?1 AND d.coordinator_id=?2 AND a.role='write...` | **SCAN a USING INDEX task_admissions_writer**<br>SEARCH d USING INDEX sqlite_autoindex_task_admission_delegations_1 (attempt_id=?)<br>*Allowed:* live writer admissions only (unique partial index) |
| `task_coordination_remember` | `SELECT repository_key,selection_json FROM task_coordination_known WHERE domain_id=?1` | SEARCH task_coordination_known USING INDEX sqlite_autoindex_task_coordination_known_1 (domain_id=?) |
| `task_coordination_remember` | `INSERT INTO task_coordination_known(domain_id,repository_key,selection_json) VALUES(?1,?2,?3)` |  |
| `task_coordination_replay` | `SELECT request_json FROM task_coordination_domains WHERE domain_id=?1` | SEARCH task_coordination_domains USING INDEX sqlite_autoindex_task_coordination_domains_1 (domain_id=?) |
| `task_coordination_binding` | `SELECT record_json FROM task_coordination_bindings WHERE attempt_id=?1` | SEARCH task_coordination_bindings USING INDEX sqlite_autoindex_task_coordination_bindings_1 (attempt_id=?) |
| `task_coordination_bind` | `SELECT record_json FROM task_coordination_bindings WHERE attempt_id=?1` | SEARCH task_coordination_bindings USING INDEX sqlite_autoindex_task_coordination_bindings_1 (attempt_id=?) |
| `task_coordination_bind` | `INSERT INTO task_coordination_bindings(attempt_id,repository_key,selection_json,record_json) VALUES(?1,?2,?3,?4)` |  |
| `task_coordination_bound_domains` | `SELECT selection_json FROM task_coordination_bindings WHERE repository_key=?1 UNION SELECT selection_json FROM task_coordination_known WHERE repository_key=?...` | MERGE (UNION)<br>LEFT<br>SEARCH task_coordination_bindings USING INDEX task_coordination_bindings_repository (repository_key=?)<br>**USE TEMP B-TREE FOR ORDER BY**<br>RIGHT<br>SEARCH task_coordination_known USING INDEX task_coordination_known_repository (repository_key=?)<br>**USE TEMP B-TREE FOR ORDER BY**<br>*Allowed:* UNION of one repository's bound and known domains (indexed) |
| `task_coordination_create` | `SELECT request_json FROM task_coordination_domains WHERE domain_id=?1` | SEARCH task_coordination_domains USING INDEX sqlite_autoindex_task_coordination_domains_1 (domain_id=?) |
| `task_coordination_create` | `INSERT INTO task_coordination_domains(domain_id,repository_key,coordinator_id,request_json,record_json,revision,created_ms) VALUES(?1,?2,?3,?4,?5,1,?6)` |  |
| `task_coordination_stop` | `UPDATE task_coordination_domains SET stopped_ms=?1,revision=?2,record_json=?3 WHERE domain_id=?4` | SEARCH task_coordination_domains USING INDEX sqlite_autoindex_task_coordination_domains_1 (domain_id=?) |
| `task_coordination_domains` | `SELECT record_json FROM task_coordination_domains WHERE repository_key=?1 ORDER BY created_ms DESC,domain_id LIMIT 65` | SEARCH task_coordination_domains USING INDEX task_coordination_repository (repository_key=?)<br>**USE TEMP B-TREE FOR LAST TERM OF ORDER BY**<br>*Allowed:* one repository's domains; the sort orders ties only |
| `task_coordination_observe` | `INSERT INTO task_coordination_observations(domain_id,repository_key,coordinator_id,record_json,observed_ms) VALUES(?1,?2,?3,?4,?5) ON CONFLICT(domain_id) DO ...` |  |
| `task_coordination_observations` | `SELECT record_json,observed_ms FROM task_coordination_observations WHERE repository_key=?1 ORDER BY observed_ms DESC,domain_id LIMIT 65` | SEARCH task_coordination_observations USING INDEX task_coordination_observed_repository (repository_key=?)<br>**USE TEMP B-TREE FOR LAST TERM OF ORDER BY**<br>*Allowed:* one repository's observations; the sort orders ties only |

#### `noli-core/src/task_dispatcher.rs`

| Site | Statement | Plan |
| --- | --- | --- |
| `read_control` | `SELECT policy_json,epoch,stopped FROM task_dispatcher_projects WHERE project_id=?1` | SEARCH task_dispatcher_projects USING INDEX sqlite_autoindex_task_dispatcher_projects_1 (project_id=?) |
| `set_state` | `UPDATE task_dispatcher_items SET state=?3,revision=revision+1,updated_ms=?4 WHERE project_id=?1 AND issue_key=?2 AND state<>?3` | SEARCH task_dispatcher_items USING INDEX sqlite_autoindex_task_dispatcher_items_1 (project_id=? AND issue_key=?) |
| `WORKSPACE_THREAD_PATHS` | `SELECT DISTINCT workspace_path FROM threads WHERE project_id=?1 AND workspace_kind='worktree'` | SEARCH threads USING COVERING INDEX threads_project_worktrees (project_id=?) |
| `WORKSPACE_OCCUPANCY` | `SELECT DISTINCT workspace_path,0 FROM threads WHERE project_id=?1 AND workspace_kind='worktree' UNION SELECT json_extract(record_json,'$.workspace_path'),1 F...` | MERGE (UNION)<br>LEFT<br>SEARCH threads USING COVERING INDEX threads_project_worktrees (project_id=?)<br>**USE TEMP B-TREE FOR DISTINCT**<br>**USE TEMP B-TREE FOR LAST TERM OF ORDER BY**<br>RIGHT<br>SEARCH a USING INDEX task_attempt_project_phase (project_id=?)<br>CORRELATED SCALAR SUBQUERY 2<br>SEARCH t USING COVERING INDEX sqlite_autoindex_threads_1 (id=?)<br>**USE TEMP B-TREE FOR ORDER BY**<br>*Allowed:* one project's worktree paths (perf_tests dispatcher_workspace_occupancy_reads_only_its_project) |
| `SNAPSHOT_ITEMS` | `SELECT issue_json,state,attempt_id,revision,updated_ms,detail FROM task_dispatcher_items WHERE project_id=?1 ORDER BY created_ms,issue_key LIMIT 257` | SEARCH task_dispatcher_items USING INDEX task_dispatcher_items_order (project_id=?) |
| `PENDING_ITEMS` | `SELECT issue_json,attempt_id FROM task_dispatcher_items i WHERE project_id=?1 AND (state NOT IN ('ineligible','completed','stopped') OR EXISTS(SELECT 1 FROM ...` | SEARCH i USING INDEX task_dispatcher_items_order (project_id=?)<br>CORRELATED SCALAR SUBQUERY 1<br>SEARCH r USING INDEX sqlite_autoindex_task_dispatcher_reservations_2 (attempt_id=?) |
| `ACTIVE_RESERVATIONS` | `SELECT count(*) FROM task_dispatcher_reservations WHERE project_id=?1 AND active=1` | SEARCH task_dispatcher_reservations USING COVERING INDEX task_dispatcher_one_admission (project_id=?) |
| `HELD_RESERVATIONS` | `SELECT count(*) FROM task_dispatcher_reservations INDEXED BY task_dispatcher_reservations_held WHERE project_id=?1 AND workspace_held=1 AND attempt_id IS NULL` | SEARCH task_dispatcher_reservations USING INDEX task_dispatcher_reservations_held (project_id=?) |
| `BUDGET_RESERVATIONS` | `SELECT model,reserved_usd_micros,actual_usd_micros,usage_complete,day_start_ms,active,attempt_id FROM task_dispatcher_reservations WHERE project_id=?1 AND da...` | COMPOUND QUERY<br>LEFT-MOST SUBQUERY<br>SEARCH task_dispatcher_reservations USING INDEX task_dispatcher_daily_budget (project_id=? AND day_start_ms=?)<br>UNION ALL<br>SEARCH task_dispatcher_reservations USING INDEX task_dispatcher_reservations_open (project_id=?) |
| `RELEASED_RESERVATIONS_RETENTION` | `DELETE FROM task_dispatcher_reservations INDEXED BY task_dispatcher_reservations_released WHERE project_id=?1 AND attempt_id IS NULL AND active=0 AND usage_c...` | SEARCH task_dispatcher_reservations USING INDEX task_dispatcher_reservations_released (project_id=? AND day_start_ms<?) |
| `CLOSED_ITEMS_RETENTION` | `DELETE FROM task_dispatcher_items WHERE project_id=?1 AND attempt_id IS NULL AND state='ineligible' AND observed_ms<?2 AND json_extract(observation_json,'$.s...` | SEARCH task_dispatcher_items USING INDEX task_dispatcher_items_closed (project_id=? AND observed_ms<?)<br>CORRELATED SCALAR SUBQUERY 1<br>SEARCH r USING COVERING INDEX task_dispatcher_reservations_item (project_id=? AND issue_key=?)<br>SEARCH task_dispatcher_reservations USING COVERING INDEX task_dispatcher_reservations_item (project_id=? AND issue_key=?) |
| `bind_permit` | `SELECT EXISTS(SELECT 1 FROM task_dispatcher_reservations r JOIN task_dispatcher_items i ON i.project_id=r.project_id AND i.issue_key=r.issue_key WHERE r.id=?...` | SCAN CONSTANT ROW<br>SCALAR SUBQUERY 1<br>SEARCH r USING INDEX sqlite_autoindex_task_dispatcher_reservations_1 (id=?)<br>SEARCH i USING INDEX sqlite_autoindex_task_dispatcher_items_1 (project_id=? AND issue_key=?) |
| `bind_permit` | `SELECT observation_json FROM task_dispatcher_items WHERE project_id=?1 AND issue_key=?2` | SEARCH task_dispatcher_items USING INDEX sqlite_autoindex_task_dispatcher_items_1 (project_id=? AND issue_key=?) |
| `bind_permit` | `UPDATE task_dispatcher_reservations SET attempt_id=?2 WHERE id=?1` | SEARCH task_dispatcher_reservations USING INDEX sqlite_autoindex_task_dispatcher_reservations_1 (id=?) |
| `bind_permit` | `UPDATE task_dispatcher_items SET attempt_id=?3,revision=revision+1 WHERE project_id=?1 AND issue_key=?2` | SEARCH task_dispatcher_items USING INDEX sqlite_autoindex_task_dispatcher_items_1 (project_id=? AND issue_key=?) |
| `task_dispatcher_policy_projects` | `SELECT p.id,json_extract(f.repository,'$.forge'),json_extract(f.repository,'$.key') FROM projects p JOIN project_forge f ON f.project_id=p.id WHERE f.reposit...` | **SCAN p USING INDEX sqlite_autoindex_projects_1**<br>SEARCH f USING INDEX sqlite_autoindex_project_forge_1 (project_id=?)<br>**USE TEMP B-TREE FOR ORDER BY**<br>*Allowed:* configured projects (tens) |
| `commit_dispatcher` | `SELECT EXISTS(SELECT 1 FROM projects WHERE id=?1)` | SCAN CONSTANT ROW<br>SCALAR SUBQUERY 1<br>SEARCH projects USING COVERING INDEX sqlite_autoindex_projects_1 (id=?) |
| `commit_dispatcher` | `SELECT a.thread_id,a.project_id FROM task_attempts a JOIN threads t ON t.id=a.thread_id WHERE a.attempt_id=?1 AND t.deleted_ms IS NULL` | SEARCH a USING INDEX sqlite_autoindex_task_attempts_1 (attempt_id=?)<br>SEARCH t USING INDEX sqlite_autoindex_threads_1 (id=?) |
| `task_dispatcher_waiting_for_budget` | `SELECT EXISTS(SELECT 1 FROM task_dispatcher_items WHERE project_id=?1 AND state='waiting_for_budget')` | SCAN CONSTANT ROW<br>SCALAR SUBQUERY 1<br>SEARCH task_dispatcher_items USING COVERING INDEX task_dispatcher_selection (project_id=? AND state=?) |
| `task_dispatcher_native_state` | `SELECT EXISTS(SELECT 1 FROM input_requests WHERE thread_id=?1 AND state='live'),EXISTS(SELECT 1 FROM operations WHERE thread_id=?1 AND state='outcome_unknown...` | SCAN CONSTANT ROW<br>SCALAR SUBQUERY 1<br>SEARCH input_requests USING COVERING INDEX input_requests_live_thread (thread_id=?)<br>SCALAR SUBQUERY 2<br>SEARCH operations USING COVERING INDEX operations_thread_state (thread_id=? AND state=?)<br>SCALAR SUBQUERY 3<br>SEARCH turns USING INDEX turns_thread_delivery_created (thread_id=? AND delivery=?) |
| `task_dispatcher_accounting_budget` | `SELECT project_id,model,reserved_usd_micros,created_ms FROM task_dispatcher_reservations WHERE attempt_id=?1` | SEARCH task_dispatcher_reservations USING INDEX sqlite_autoindex_task_dispatcher_reservations_2 (attempt_id=?) |
| `task_dispatcher_error` | `UPDATE task_dispatcher_projects SET error=?2,retry_count=CASE WHEN ?2 IS NULL THEN 0 ELSE retry_count END WHERE project_id=?1` | SEARCH task_dispatcher_projects USING INDEX sqlite_autoindex_task_dispatcher_projects_1 (project_id=?) |
| `task_dispatcher_retry_due` | `UPDATE task_dispatcher_projects SET retry_count=min(retry_count+1,16) WHERE project_id=?1` | SEARCH task_dispatcher_projects USING INDEX sqlite_autoindex_task_dispatcher_projects_1 (project_id=?) |
| `task_dispatcher_retry_due` | `SELECT retry_count FROM task_dispatcher_projects WHERE project_id=?1` | SEARCH task_dispatcher_projects USING INDEX sqlite_autoindex_task_dispatcher_projects_1 (project_id=?) |
| `task_dispatcher_permit_attempt` | `SELECT attempt_id FROM task_dispatcher_reservations WHERE id=?1` | SEARCH task_dispatcher_reservations USING INDEX sqlite_autoindex_task_dispatcher_reservations_1 (id=?) |
| `task_dispatcher_fail` | `UPDATE task_dispatcher_reservations SET active=0,workspace_held=0,usage_complete=1,actual_usd_micros=0 WHERE id=?1 AND active=1 AND attempt_id IS NULL` | SEARCH task_dispatcher_reservations USING INDEX sqlite_autoindex_task_dispatcher_reservations_1 (id=?) |
| `task_dispatcher_configure` | `INSERT INTO task_dispatcher_projects(project_id,policy_json,stopped) VALUES(?1,?2,0) ON CONFLICT(project_id) DO UPDATE SET policy_json=excluded.policy_json,e...` |  |
| `task_dispatcher_configure` | `UPDATE task_dispatcher_reservations SET active=0,workspace_held=0,usage_complete=1,actual_usd_micros=0 WHERE project_id=?1 AND attempt_id IS NULL AND epoch<>...` | SEARCH task_dispatcher_reservations USING INDEX sqlite_autoindex_task_dispatcher_reservations_2 (attempt_id=?)<br>SCALAR SUBQUERY 1<br>SEARCH task_dispatcher_projects USING INDEX sqlite_autoindex_task_dispatcher_projects_1 (project_id=?) |
| `task_dispatcher_configure` | `UPDATE task_dispatcher_items SET state='eligible',revision=revision+1 WHERE project_id=?1 AND state='admitting' AND attempt_id IS NULL AND NOT EXISTS(SELECT ...` | SEARCH task_dispatcher_items USING INDEX task_dispatcher_selection (project_id=? AND state=?)<br>CORRELATED SCALAR SUBQUERY 1<br>SEARCH r USING COVERING INDEX task_dispatcher_one_admission (project_id=? AND issue_key=?) |
| `task_dispatcher_stop` | `INSERT INTO task_dispatcher_projects(project_id,policy_json,stopped) VALUES(?1,?2,1) ON CONFLICT(project_id) DO NOTHING` |  |
| `task_dispatcher_stop` | `UPDATE task_dispatcher_projects SET stopped=1,epoch=epoch+1 WHERE project_id=?1 AND stopped=0` | SEARCH task_dispatcher_projects USING INDEX sqlite_autoindex_task_dispatcher_projects_1 (project_id=?) |
| `task_dispatcher_stop` | `UPDATE task_dispatcher_reservations SET active=0,workspace_held=0,usage_complete=1,actual_usd_micros=0 WHERE project_id=?1 AND attempt_id IS NULL` | SEARCH task_dispatcher_reservations USING INDEX sqlite_autoindex_task_dispatcher_reservations_2 (attempt_id=?) |
| `task_dispatcher_stop` | `UPDATE task_dispatcher_items SET state='stopped',revision=revision+1 WHERE project_id=?1 AND state='admitting' AND attempt_id IS NULL` | SEARCH task_dispatcher_items USING INDEX task_dispatcher_selection (project_id=? AND state=?) |
| `task_dispatcher_stop` | `SELECT attempt_id FROM task_dispatcher_reservations WHERE project_id=?1 AND active=1 AND attempt_id IS NOT NULL ORDER BY created_ms,id` | SEARCH task_dispatcher_reservations USING INDEX task_dispatcher_reservations_open (project_id=?)<br>**USE TEMP B-TREE FOR ORDER BY**<br>*Allowed:* one project's active reservations |
| `task_dispatcher_resume` | `UPDATE task_dispatcher_projects SET stopped=0,epoch=epoch+1 WHERE project_id=?1 AND epoch=?2 AND stopped=1` | SEARCH task_dispatcher_projects USING INDEX sqlite_autoindex_task_dispatcher_projects_1 (project_id=?) |
| `task_dispatcher_reauthorize` | `SELECT issue_key,observation_json FROM task_dispatcher_items WHERE project_id=?1 AND attempt_id IS NULL AND state<>'ineligible'` | SEARCH task_dispatcher_items USING INDEX task_dispatcher_items_order (project_id=?) |
| `task_dispatcher_reauthorize` | `UPDATE task_dispatcher_reservations SET active=0,workspace_held=0,usage_complete=1,actual_usd_micros=0 WHERE project_id=?1 AND issue_key=?2 AND attempt_id IS...` | SEARCH task_dispatcher_reservations USING INDEX sqlite_autoindex_task_dispatcher_reservations_2 (attempt_id=?) |
| `task_dispatcher_observe` | `INSERT INTO task_dispatcher_items(project_id,issue_key,issue_json,observation_json,observed_ms,created_ms,state,updated_ms) VALUES(?1,?2,?3,?4,?5,?6,?7,?5) O...` |  |
| `task_dispatcher_observe` | `UPDATE task_dispatcher_reservations SET active=0,workspace_held=0,usage_complete=1,actual_usd_micros=0 WHERE project_id=?1 AND issue_key=?2 AND attempt_id IS...` | SEARCH task_dispatcher_reservations USING INDEX sqlite_autoindex_task_dispatcher_reservations_2 (attempt_id=?) |
| `task_dispatcher_reserve_next` | `SELECT issue_key,observation_json,revision FROM task_dispatcher_items WHERE project_id=?1 AND attempt_id IS NULL AND state IN ('eligible','waiting_for_capaci...` | SEARCH task_dispatcher_items USING INDEX task_dispatcher_items_order (project_id=?) |
| `task_dispatcher_reserve_next` | `INSERT INTO task_dispatcher_reservations(id,project_id,issue_key,epoch,item_revision,day_start_ms,model,reserved_usd_micros,created_ms) VALUES(?1,?2,?3,?4,?5...` |  |
| `task_dispatcher_retry` | `UPDATE task_dispatcher_reservations SET active=0,workspace_held=0,usage_complete=1,actual_usd_micros=0 WHERE id=?1 AND active=1 AND attempt_id IS NULL` | SEARCH task_dispatcher_reservations USING INDEX sqlite_autoindex_task_dispatcher_reservations_1 (id=?) |
| `task_dispatcher_retry` | `UPDATE task_dispatcher_items SET state='retryable_error',retry_after_ms=?3,revision=revision+1,updated_ms=?4 WHERE project_id=?1 AND issue_key=?2 AND attempt...` | SEARCH task_dispatcher_items USING INDEX sqlite_autoindex_task_dispatcher_items_1 (project_id=? AND issue_key=?) |
| `task_dispatcher_recover` | `UPDATE task_dispatcher_projects SET epoch=epoch+1` | **SCAN task_dispatcher_projects**<br>*Allowed:* startup recovery; one row per project |
| `task_dispatcher_recover` | `UPDATE task_dispatcher_reservations SET active=0,workspace_held=0,usage_complete=1,actual_usd_micros=0 WHERE attempt_id IS NULL` | SEARCH task_dispatcher_reservations USING INDEX sqlite_autoindex_task_dispatcher_reservations_2 (attempt_id=?) |
| `task_dispatcher_recover` | `UPDATE task_dispatcher_items SET state=CASE WHEN attempt_id IS NULL THEN 'eligible' ELSE 'reconciliation_required' END,revision=revision+1,updated_ms=?1 WHER...` | **SCAN task_dispatcher_items**<br>*Allowed:* startup recovery |
| `task_dispatcher_forget_project` | `DELETE FROM task_dispatcher_reservations WHERE project_id=?1` | SEARCH task_dispatcher_reservations USING COVERING INDEX task_dispatcher_reservations_item (project_id=?) |
| `task_dispatcher_forget_project` | `DELETE FROM task_dispatcher_items WHERE project_id=?1` | SEARCH task_dispatcher_items USING COVERING INDEX task_dispatcher_items_order (project_id=?)<br>SEARCH task_dispatcher_reservations USING COVERING INDEX task_dispatcher_reservations_item (project_id=? AND issue_key=?) |
| `task_dispatcher_forget_project` | `DELETE FROM task_dispatcher_projects WHERE project_id=?1` | SEARCH task_dispatcher_projects USING INDEX sqlite_autoindex_task_dispatcher_projects_1 (project_id=?)<br>SEARCH task_dispatcher_items USING COVERING INDEX task_dispatcher_items_order (project_id=?) |
| `task_dispatcher_forget_project` | `DELETE FROM task_schedule_wakes WHERE machine_id=?1 AND project_id=?2` | SEARCH task_schedule_wakes USING INDEX sqlite_autoindex_task_schedule_wakes_1 (machine_id=? AND project_id=?) |
| `task_dispatcher_attempt_state` | `SELECT state,revision FROM task_dispatcher_items WHERE attempt_id=?1` | SEARCH task_dispatcher_items USING INDEX task_dispatcher_items_attempt (attempt_id=?) |
| `task_dispatcher_confirm_stopped` | `SELECT state IN ('stopped','released') FROM task_admissions WHERE attempt_id=?1` | SEARCH task_admissions USING INDEX sqlite_autoindex_task_admissions_1 (attempt_id=?) |
| `task_dispatcher_confirm_stopped` | `UPDATE task_dispatcher_items SET state='stopped',revision=revision+1,updated_ms=?2 WHERE attempt_id=?1 AND state<>'stopped'` | SEARCH task_dispatcher_items USING INDEX task_dispatcher_items_attempt (attempt_id=?) |
| `task_dispatcher_confirm_stopped` | `UPDATE task_dispatcher_reservations SET active=0 WHERE attempt_id=?1` | SEARCH task_dispatcher_reservations USING INDEX sqlite_autoindex_task_dispatcher_reservations_2 (attempt_id=?) |
| `task_dispatcher_transition` | `UPDATE task_dispatcher_items SET state=?3,revision=revision+1,updated_ms=?4 WHERE attempt_id=?1 AND revision=?2 AND state NOT IN ('completed','stopped')` | SEARCH task_dispatcher_items USING INDEX task_dispatcher_items_attempt (attempt_id=?) |
| `task_dispatcher_account` | `SELECT state IN ('stopped','released') FROM task_admissions WHERE attempt_id=?1` | SEARCH task_admissions USING INDEX sqlite_autoindex_task_admissions_1 (attempt_id=?) |
| `task_dispatcher_account` | `UPDATE task_dispatcher_reservations SET actual_usd_micros=CASE WHEN ?2 IS NULL THEN actual_usd_micros ELSE max(coalesce(actual_usd_micros,0),?2) END,usage_co...` | SEARCH task_dispatcher_reservations USING INDEX sqlite_autoindex_task_dispatcher_reservations_2 (attempt_id=?) |
| `task_dispatcher_thread_budget` | `SELECT r.attempt_id,r.project_id,r.model,r.reserved_usd_micros,r.created_ms,r.active AND d.state='active' FROM task_dispatcher_reservations r JOIN task_attem...` | SEARCH a USING INDEX sqlite_autoindex_task_attempts_2 (thread_id=?)<br>SEARCH r USING INDEX sqlite_autoindex_task_dispatcher_reservations_2 (attempt_id=?)<br>SEARCH d USING INDEX sqlite_autoindex_task_admissions_1 (attempt_id=?) |
| `task_dispatcher_snapshot` | `SELECT error FROM task_dispatcher_projects WHERE project_id=?1` | SEARCH task_dispatcher_projects USING INDEX sqlite_autoindex_task_dispatcher_projects_1 (project_id=?) |
| `BATCH` | `SELECT observation_json FROM task_dispatcher_items WHERE project_id=?1 AND issue_key IN (?2,?3) AND attempt_id IS NULL` | SEARCH task_dispatcher_items USING INDEX sqlite_autoindex_task_dispatcher_items_1 (project_id=? AND issue_key=?) |

#### `noli-core/src/task_progress.rs`

| Site | Statement | Plan |
| --- | --- | --- |
| `load` | `SELECT association_json,kind,revision,event_revision,status,desired_body,desired_digest,published_body,comment_json,author_id,command_id,operation_id,updated...` | SEARCH task_publications USING INDEX sqlite_autoindex_task_publications_3 (attempt_id=? AND kind=?) |
| `policy` | `SELECT policy,revision FROM task_progress_policy WHERE attempt_id=?1` | SEARCH task_progress_policy USING INDEX sqlite_autoindex_task_progress_policy_1 (attempt_id=?) |
| `assert_association` | `SELECT record_json FROM task_attempts WHERE attempt_id=?1` | SEARCH task_attempts USING INDEX sqlite_autoindex_task_attempts_1 (attempt_id=?) |
| `assert_admission` | `SELECT state='active' AND revision=?2 FROM task_admissions WHERE attempt_id=?1` | SEARCH task_admissions USING INDEX sqlite_autoindex_task_admissions_1 (attempt_id=?) |
| `assert_prepare_in` | `SELECT association_json,kind,revision,event_revision,status,desired_body,desired_digest,published_body,comment_json,author_id,command_id,operation_id,updated...` | SEARCH task_publications USING INDEX sqlite_autoindex_task_publications_1 (command_id=?) |
| `assert_prepare_in` | `SELECT operation_id FROM forge_mutations WHERE command_id=?1` | SEARCH forge_mutations USING INDEX sqlite_autoindex_forge_mutations_2 (command_id=?) |
| `assert_send_in` | `SELECT association_json,kind,revision,event_revision,status,desired_body,desired_digest,published_body,comment_json,author_id,command_id,operation_id,updated...` | SEARCH task_publications USING INDEX sqlite_autoindex_task_publications_2 (operation_id=?) |
| `task_progress_set_policy` | `INSERT INTO task_progress_policy(attempt_id,policy,revision) VALUES(?1,?2,?3) ON CONFLICT(attempt_id) DO UPDATE SET policy=excluded.policy,revision=excluded....` |  |
| `task_publication_operation` | `SELECT operation_id FROM forge_mutations WHERE command_id=?1` | SEARCH forge_mutations USING INDEX sqlite_autoindex_forge_mutations_2 (command_id=?) |
| `task_publication_for_operation` | `SELECT association_json,kind,revision,event_revision,status,desired_body,desired_digest,published_body,comment_json,author_id,command_id,operation_id,updated...` | SEARCH task_publications USING INDEX sqlite_autoindex_task_publications_2 (operation_id=?) |
| `task_publication_apply_receipt` | `SELECT association_json,kind,revision,event_revision,status,desired_body,desired_digest,published_body,comment_json,author_id,command_id,operation_id,updated...` | SEARCH task_publications USING INDEX sqlite_autoindex_task_publications_1 (command_id=?) |
| `task_publication_reserve` | `SELECT operation_id FROM forge_mutations WHERE command_id=?1` | SEARCH forge_mutations USING INDEX sqlite_autoindex_forge_mutations_2 (command_id=?) |
| `task_publication_reserve` | `INSERT INTO task_publications(attempt_id,kind,association_json,revision,event_revision,status,desired_body,desired_digest,command_id,updated_ms,admission_rev...` |  |
| `publication_update` | `SELECT m.state='prepared' AND a.state='denied' FROM forge_mutations m JOIN forge_approvals a USING(operation_id) WHERE m.operation_id=?1` | SEARCH a USING INDEX sqlite_autoindex_forge_approvals_1 (operation_id=?)<br>SEARCH m USING INDEX sqlite_autoindex_forge_mutations_1 (operation_id=?) |
| `publication_update` | `UPDATE task_publications SET revision=?3,status=?4,operation_id=?5,comment_json=coalesce(?6,comment_json),author_id=coalesce(?7,author_id),published_body=coa...` | SEARCH task_publications USING INDEX sqlite_autoindex_task_publications_3 (attempt_id=? AND kind=?) |

#### `noli-core/src/task_saga.rs`

| Site | Statement | Plan |
| --- | --- | --- |
| `resolve_task_key_in` | `SELECT task_key FROM task_issue_aliases WHERE alias_key=?1` | SEARCH task_issue_aliases USING INDEX sqlite_autoindex_task_issue_aliases_1 (alias_key=?) |
| `UNMARKED_PENDING_ATTEMPTS` | `SELECT record_json FROM task_attempts WHERE phase NOT IN ('active','compensated') AND json_extract(record_json,'$.blocked_reason') IS NOT ?1 ORDER BY created...` | **SCAN task_attempts USING INDEX task_attempt_unsettled**<br>*Allowed:* the unsettled attempts only |
| `load_in` | `SELECT record_json FROM task_attempts WHERE attempt_id=?1` | SEARCH task_attempts USING INDEX sqlite_autoindex_task_attempts_1 (attempt_id=?) |
| `release_start_in` | `UPDATE task_attempts SET start_slot=0 WHERE attempt_id=?1` | SEARCH task_attempts USING INDEX sqlite_autoindex_task_attempts_1 (attempt_id=?) |
| `reconcile_issue_in` | `UPDATE task_attempts SET revision=?2,record_json=?3,updated_ms=?4 WHERE attempt_id=?1 AND revision=?5` | SEARCH task_attempts USING INDEX sqlite_autoindex_task_attempts_1 (attempt_id=?) |
| `reconcile_moved_issue_in` | `SELECT task_key FROM task_attempts WHERE attempt_id=?1` | SEARCH task_attempts USING INDEX sqlite_autoindex_task_attempts_1 (attempt_id=?) |
| `reconcile_moved_issue_in` | `SELECT task_key FROM task_issue_aliases WHERE alias_key=?1` | SEARCH task_issue_aliases USING INDEX sqlite_autoindex_task_issue_aliases_1 (alias_key=?) |
| `reconcile_moved_issue_in` | `INSERT OR IGNORE INTO task_issue_aliases(alias_key,task_key) VALUES(?1,?2)` |  |
| `reconcile_moved_issue_in` | `UPDATE task_attempts SET revision=?2,record_json=?3,updated_ms=?4 WHERE attempt_id=?1 AND revision=?5` | SEARCH task_attempts USING INDEX sqlite_autoindex_task_attempts_1 (attempt_id=?) |
| `task_attempt_for_thread` | `SELECT record_json FROM task_attempts WHERE thread_id=?1` | SEARCH task_attempts USING INDEX sqlite_autoindex_task_attempts_2 (thread_id=?) |
| `task_attempt` | `SELECT record_json FROM task_attempts WHERE attempt_id=?1` | SEARCH task_attempts USING INDEX sqlite_autoindex_task_attempts_1 (attempt_id=?) |
| `task_attempts_for_issue` | `SELECT record_json FROM task_attempts WHERE task_key=?1 ORDER BY created_ms DESC,attempt_id DESC LIMIT 100` | SEARCH task_attempts USING INDEX task_attempt_issue_history (task_key=?) |
| `task_attempts_mark_interrupted` | `UPDATE task_attempts SET revision=?2,record_json=?3,updated_ms=?4 WHERE attempt_id=?1 AND revision=?5` | SEARCH task_attempts USING INDEX sqlite_autoindex_task_attempts_1 (attempt_id=?) |
| `task_attempt_reserve_inner` | `INSERT OR IGNORE INTO task_issue_aliases(alias_key,task_key) VALUES(?1,?2)` |  |
| `task_attempt_reserve_inner` | `SELECT record_json FROM task_attempts WHERE task_key=?1 AND project_id=?2 AND role=?3 AND start_slot=1` | SEARCH task_attempts USING INDEX task_attempt_start_slot (task_key=? AND project_id=? AND role=?) |
| `task_attempt_reserve_inner` | `INSERT INTO task_attempts(attempt_id,task_key,project_id,thread_id,phase,revision,record_json,created_ms,updated_ms,role) VALUES(?1,?2,?3,?4,'reserved',0,?5,...` |  |
| `task_attempt_advance` | `UPDATE task_attempts SET phase=?2,revision=?3,record_json=?4,updated_ms=?5 WHERE attempt_id=?1 AND revision=?6` | SEARCH task_attempts USING INDEX sqlite_autoindex_task_attempts_1 (attempt_id=?) |

#### `noli-core/src/task_schedules.rs`

| Site | Statement | Plan |
| --- | --- | --- |
| `schedule` | `SELECT revision,spec_json,paused,deleted,next_ms,created_ms FROM task_schedules WHERE id=?1` | SEARCH task_schedules USING INDEX sqlite_autoindex_task_schedules_1 (id=?) |
| `insert_run` | `SELECT EXISTS(SELECT 1 FROM task_schedule_runs WHERE schedule_id=?1 AND state IN ('pending','admitting','admitted','waiting_for_input','goal_paused','unknown'))` | SCAN CONSTANT ROW<br>SCALAR SUBQUERY 1<br>SEARCH task_schedule_runs USING COVERING INDEX task_schedule_runs_state (state=? AND schedule_id=?) |
| `insert_run` | `SELECT count(*) FROM task_schedule_runs WHERE schedule_id=?1 AND recorded_ms>=?2 AND recorded_ms<?3 AND state NOT IN ('skipped_overlap','skipped_budget','ski...` | SEARCH task_schedule_runs USING INDEX task_schedule_history (schedule_id=? AND recorded_ms>? AND recorded_ms<?) |
| `insert_run` | `INSERT INTO task_schedule_runs(id,schedule_id,schedule_revision,manual,scheduled_ms,recorded_ms,ended_ms,state,thread_id,command_id,turn_id,spec_json,creator...` | SEARCH task_schedules USING INDEX sqlite_autoindex_task_schedules_1 (id=?) |
| `insert_due` | `INSERT OR IGNORE INTO task_schedule_due(id,machine_id,target_json,scheduled_ms,observed_ms) VALUES(?1,?2,?3,?4,?5)` |  |
| `task_schedules` | `SELECT id FROM task_schedules WHERE machine_id=?1 AND deleted=0 ORDER BY created_ms,id` | **SCAN task_schedules**<br>**USE TEMP B-TREE FOR ORDER BY**<br>*Allowed:* the user's schedules (tens) |
| `save_task_schedule` | `UPDATE task_schedules SET revision=revision+1,spec_json=?2,next_ms=?3,creator_scope=?4 WHERE id=?1` | SEARCH task_schedules USING INDEX sqlite_autoindex_task_schedules_1 (id=?) |
| `save_task_schedule` | `UPDATE task_schedule_runs SET state='cancelled',ended_ms=?2,detail='Schedule edited before admission' WHERE schedule_id=?1 AND state='pending'` | SEARCH task_schedule_runs USING INDEX task_schedule_runs_state (state=? AND schedule_id=?) |
| `save_task_schedule` | `INSERT INTO task_schedules(id,machine_id,revision,creator_scope,spec_json,paused,next_ms,created_ms) VALUES(?1,?2,1,?3,?4,0,?5,?6)` |  |
| `set_task_schedule_state` | `UPDATE task_schedules SET revision=revision+1,paused=?2,deleted=?3,next_ms=?4 WHERE id=?1` | SEARCH task_schedules USING INDEX sqlite_autoindex_task_schedules_1 (id=?) |
| `set_task_schedule_state` | `UPDATE task_schedule_runs SET state='cancelled',ended_ms=?2,detail='Schedule paused, resumed or deleted before admission' WHERE schedule_id=?1 AND state='pen...` | SEARCH task_schedule_runs USING INDEX task_schedule_runs_state (state=? AND schedule_id=?) |
| `schedule_tick` | `SELECT id FROM task_schedules WHERE machine_id=?1 AND paused=0 AND deleted=0 AND next_ms<=?2 ORDER BY next_ms,id LIMIT 128` | SEARCH task_schedules USING INDEX task_schedules_due (machine_id=? AND next_ms<?)<br>**USE TEMP B-TREE FOR LAST TERM OF ORDER BY**<br>*Allowed:* due schedules seek task_schedules_due; the sort only orders ties of next_ms |
| `schedule_tick` | `UPDATE task_schedules SET next_ms=?2 WHERE id=?1` | SEARCH task_schedules USING INDEX sqlite_autoindex_task_schedules_1 (id=?) |
| `schedule_tick` | `SELECT project_id,trigger_key,due_ms FROM task_schedule_wakes WHERE machine_id=?1 AND due_ms<=?2 ORDER BY due_ms LIMIT 128` | SEARCH task_schedule_wakes USING INDEX task_schedule_wakes_due (machine_id=? AND due_ms<?) |
| `schedule_tick` | `DELETE FROM task_schedule_wakes WHERE machine_id=?1 AND project_id=?2 AND trigger_key=?3` | SEARCH task_schedule_wakes USING INDEX sqlite_autoindex_task_schedule_wakes_1 (machine_id=? AND project_id=? AND trigger_key=?) |
| `next_schedule_due` | `SELECT min(next_ms) FROM task_schedules WHERE machine_id=?1 AND paused=0 AND deleted=0` | SEARCH task_schedules USING COVERING INDEX task_schedules_due (machine_id=?) |
| `next_schedule_due` | `SELECT min(due_ms) FROM task_schedule_wakes WHERE machine_id=?1` | SEARCH task_schedule_wakes USING COVERING INDEX task_schedule_wakes_due (machine_id=?) |
| `upsert_dispatcher_wake` | `UPDATE task_schedule_due SET acknowledged=1 WHERE machine_id=?1 AND acknowledged=0 AND kind='dispatcher' AND target_json=?2 AND scheduled_ms<>?3` | SEARCH task_schedule_due USING INDEX task_schedule_due_queue (machine_id=? AND kind=?) |
| `upsert_dispatcher_wake` | `INSERT INTO task_schedule_wakes(machine_id,project_id,trigger_key,due_ms) VALUES(?1,?2,?3,?4) ON CONFLICT(machine_id,project_id,trigger_key) DO UPDATE SET du...` |  |
| `cancel_dispatcher_wake` | `DELETE FROM task_schedule_wakes WHERE machine_id=?1 AND project_id=?2 AND trigger_key=?3` | SEARCH task_schedule_wakes USING INDEX sqlite_autoindex_task_schedule_wakes_1 (machine_id=? AND project_id=? AND trigger_key=?) |
| `cancel_dispatcher_wake` | `UPDATE task_schedule_due SET acknowledged=1 WHERE machine_id=?1 AND acknowledged=0 AND kind='dispatcher' AND target_json=?2` | SEARCH task_schedule_due USING INDEX task_schedule_due_queue (machine_id=? AND kind=?) |
| `pending_schedule_due` | `SELECT id,target_json,scheduled_ms,observed_ms FROM task_schedule_due WHERE machine_id=?1 AND acknowledged=0 ORDER BY kind DESC,observed_ms,id LIMIT ?2` | SEARCH task_schedule_due USING INDEX task_schedule_due_queue (machine_id=?) |
| `pending_dispatcher_schedule_due` | `SELECT id,target_json,scheduled_ms,observed_ms FROM task_schedule_due WHERE machine_id=?1 AND acknowledged=0 AND kind='dispatcher' ORDER BY observed_ms,id LI...` | SEARCH task_schedule_due USING INDEX task_schedule_due_queue (machine_id=? AND kind=?) |
| `ack_schedule_due` | `UPDATE task_schedule_due SET acknowledged=1 WHERE id=?1 AND acknowledged=0 RETURNING machine_id,observed_ms` | SEARCH task_schedule_due USING INDEX sqlite_autoindex_task_schedule_due_1 (id=?) |
| `ack_schedule_due` | `DELETE FROM task_schedule_due WHERE acknowledged=1 AND kind='schedule' AND observed_ms<?1 AND scheduled_ms<?1 AND machine_id=?2` | SEARCH task_schedule_due USING INDEX task_schedule_due_retired (observed_ms<?) |
| `task_schedule_run` | `SELECT id,schedule_id,schedule_revision,manual,scheduled_ms,recorded_ms,started_ms,ended_ms,state,thread_id,command_id,turn_id,detail,observed_cost_usd,nativ...` | SEARCH task_schedule_runs USING INDEX sqlite_autoindex_task_schedule_runs_1 (id=?) |
| `bind_schedule_goal` | `UPDATE task_schedule_runs SET native_binding_id=?2,native_goal_id=COALESCE(?3,native_goal_id) WHERE id=?1 AND state='admitting' AND (native_binding_id IS NUL...` | SEARCH task_schedule_runs USING INDEX sqlite_autoindex_task_schedule_runs_1 (id=?) |
| `schedule_goal_owns_binding` | `SELECT EXISTS(SELECT 1 FROM bindings WHERE id=?1 AND thread_id=?2 AND state='active') AND NOT EXISTS(SELECT 1 FROM turns WHERE thread_id=?2)` | SCAN CONSTANT ROW<br>SCALAR SUBQUERY 1<br>SEARCH bindings USING INDEX sqlite_autoindex_bindings_1 (id=?)<br>SCALAR SUBQUERY 2<br>SEARCH turns USING COVERING INDEX turns_thread_created (thread_id=?) |
| `schedule_waiting_for_input` | `SELECT EXISTS(SELECT 1 FROM input_requests WHERE thread_id=?1 AND state='live')` | SCAN CONSTANT ROW<br>SCALAR SUBQUERY 1<br>SEARCH input_requests USING COVERING INDEX input_requests_live_thread (thread_id=?) |
| `schedule_native_admission_failed` | `SELECT EXISTS(SELECT 1 FROM operations WHERE command_id=?1 AND thread_id=?2 AND state IN ('failed','abandoned'))` | SCAN CONSTANT ROW<br>SCALAR SUBQUERY 1<br>SEARCH operations USING INDEX operations_command (command_id=?) |
| `schedule_run_owns_current_turn` | `SELECT EXISTS(SELECT 1 FROM turns t JOIN bindings b ON b.id=t.binding_id WHERE t.id=?1 AND t.thread_id=?2 AND b.state='active' AND t.id=(SELECT id FROM turns...` | SCAN CONSTANT ROW<br>SCALAR SUBQUERY 2<br>SEARCH t USING INDEX sqlite_autoindex_turns_1 (id=?)<br>SCALAR SUBQUERY 1<br>SEARCH turns USING INDEX turns_thread_created (thread_id=?)<br>SEARCH b USING INDEX sqlite_autoindex_bindings_1 (id=?) |
| `task_schedule_run_spec` | `SELECT spec_json FROM task_schedule_runs WHERE id=?1` | SEARCH task_schedule_runs USING INDEX sqlite_autoindex_task_schedule_runs_1 (id=?) |
| `task_schedule_history` | `SELECT id,schedule_id,schedule_revision,manual,scheduled_ms,recorded_ms,started_ms,ended_ms,state,thread_id,command_id,turn_id,detail,observed_cost_usd,nativ...` | SEARCH task_schedule_runs USING INDEX task_schedule_history (schedule_id=? AND (recorded_ms,id)<(?,?)) |
| `task_schedule_history` | `SELECT id,schedule_id,schedule_revision,manual,scheduled_ms,recorded_ms,started_ms,ended_ms,state,thread_id,command_id,turn_id,detail,observed_cost_usd,nativ...` | SEARCH task_schedule_runs USING INDEX task_schedule_history (schedule_id=?) |
| `claim_schedule_run` | `UPDATE task_schedule_runs SET state='admitting',started_ms=?3 WHERE id=?1 AND state='pending' AND (SELECT count(*) FROM task_schedule_runs r JOIN task_schedu...` | SEARCH task_schedule_runs USING INDEX sqlite_autoindex_task_schedule_runs_1 (id=?)<br>SCALAR SUBQUERY 1<br>SEARCH r USING COVERING INDEX task_schedule_runs_state (state=?)<br>SEARCH s USING INDEX sqlite_autoindex_task_schedules_1 (id=?)<br>CORRELATED SCALAR SUBQUERY 2<br>SEARCH s USING INDEX sqlite_autoindex_task_schedules_1 (id=?) |
| `update_schedule_run` | `UPDATE task_schedule_runs SET state=?3,ended_ms=?4,detail=?5,observed_cost_usd=?6 WHERE id=?1 AND state=?2` | SEARCH task_schedule_runs USING INDEX sqlite_autoindex_task_schedule_runs_1 (id=?) |
| `active_schedule_runs` | `SELECT id,schedule_id,schedule_revision,manual,scheduled_ms,recorded_ms,started_ms,ended_ms,state,thread_id,command_id,turn_id,detail,observed_cost_usd,nativ...` | SEARCH task_schedule_runs USING INDEX task_schedule_runs_state (state=? AND schedule_id=?)<br>LIST SUBQUERY 1<br>**SCAN task_schedules**<br>**USE TEMP B-TREE FOR ORDER BY**<br>*Allowed:* scans the user's schedules; sorts their active runs (task_schedule_runs_state) |
| `recover_schedule_runs` | `UPDATE task_schedule_runs SET state='unknown',detail='Server restarted during admission or execution; native correlation must be reconciled. No automatic rep...` | SEARCH task_schedule_runs USING COVERING INDEX task_schedule_runs_state (state=? AND schedule_id=?)<br>LIST SUBQUERY 1<br>**SCAN task_schedules**<br>*Allowed:* startup recovery; scans the user's schedules, not their runs |
| `schedule_native_state` | `SELECT state,error FROM turns WHERE id=?1 AND thread_id=?2` | SEARCH turns USING INDEX sqlite_autoindex_turns_1 (id=?) |
| `schedule_native_state` | `SELECT EXISTS(SELECT 1 FROM input_requests WHERE thread_id=?1 AND state='live')` | SCAN CONSTANT ROW<br>SCALAR SUBQUERY 1<br>SEARCH input_requests USING COVERING INDEX input_requests_live_thread (thread_id=?) |

#### `noli-core/src/task_snapshots.rs`

| Site | Statement | Plan |
| --- | --- | --- |
| `status_in` | `SELECT status_json FROM task_snapshot_heads WHERE attempt_id=?1` | SEARCH task_snapshot_heads USING INDEX sqlite_autoindex_task_snapshot_heads_1 (attempt_id=?) |
| `snapshot_in` | `SELECT record_json FROM task_issue_snapshots WHERE attempt_id=?1 AND sequence=?2` | SEARCH task_issue_snapshots USING INDEX sqlite_autoindex_task_issue_snapshots_1 (attempt_id=? AND sequence=?) |
| `save_status` | `UPDATE task_snapshot_heads SET status_json=?2 WHERE attempt_id=?1` | SEARCH task_snapshot_heads USING INDEX sqlite_autoindex_task_snapshot_heads_1 (attempt_id=?) |
| `insert_snapshot` | `INSERT INTO task_issue_snapshots(attempt_id,sequence,record_json) VALUES(?1,?2,?3)` |  |
| `publish_change` | `UPDATE task_snapshot_changes SET event_seq=?3 WHERE attempt_id=?1 AND sequence=?2 AND event_seq IS NULL` | SEARCH task_snapshot_changes USING INDEX sqlite_autoindex_task_snapshot_changes_1 (attempt_id=? AND sequence=?) |
| `task_snapshot_start_in` | `INSERT INTO task_snapshot_heads(attempt_id,status_json) VALUES(?1,?2)` |  |
| `task_snapshot_observe` | `SELECT outcome_hash FROM task_snapshot_receipts WHERE attempt_id=?1 AND request_sequence=?2` | SEARCH task_snapshot_receipts USING INDEX sqlite_autoindex_task_snapshot_receipts_1 (attempt_id=? AND request_sequence=?) |
| `task_snapshot_observe` | `INSERT INTO task_snapshot_changes(attempt_id,sequence,record_json) VALUES(?1,?2,?3)` |  |
| `task_snapshot_observe` | `INSERT INTO task_snapshot_receipts(attempt_id,request_sequence,outcome_hash) VALUES(?1,?2,?3)` |  |
| `task_snapshot_publish_pending` | `SELECT record_json FROM task_snapshot_changes WHERE attempt_id=?1 AND event_seq IS NULL ORDER BY sequence LIMIT 32` | SEARCH task_snapshot_changes USING INDEX sqlite_autoindex_task_snapshot_changes_1 (attempt_id=?) |
| `task_snapshot_notices` | `SELECT record_json FROM task_snapshot_changes WHERE attempt_id=?1 AND sequence>?2 ORDER BY sequence LIMIT 32` | SEARCH task_snapshot_changes USING INDEX sqlite_autoindex_task_snapshot_changes_1 (attempt_id=? AND sequence>?) |

#### `noli-core/src/task_watchers.rs`

| Site | Statement | Plan |
| --- | --- | --- |
| `load` | `SELECT record_json FROM task_watches WHERE watch_id=?1` | SEARCH task_watches USING INDEX sqlite_autoindex_task_watches_1 (watch_id=?) |
| `save` | `UPDATE task_watches SET record_json=?1,revision=?2,state=?3,due_ms=?4 WHERE watch_id=?5 AND revision=?6` | SEARCH task_watches USING INDEX sqlite_autoindex_task_watches_1 (watch_id=?) |
| `roll_back_validation` | `DELETE FROM task_watches WHERE watch_id=?1 AND revision=?2 AND state='validating'` | SEARCH task_watches USING INDEX sqlite_autoindex_task_watches_1 (watch_id=?)<br>SEARCH task_watch_events USING COVERING INDEX task_watch_events_watch_sequence (watch_id=?) |
| `event_rows` | `SELECT sequence,event_json FROM task_watch_events WHERE sequence>?1 ORDER BY sequence LIMIT ?2` | SEARCH task_watch_events USING INTEGER PRIMARY KEY (rowid>?) |
| `insert_native` | `INSERT INTO task_watch_events(watch_id,revision,event_key,event_json,thread_id,observed_ms,wake_state) VALUES(?1,?2,?3,?4,?5,?6,'pending')` |  |
| `compact_native` | `DELETE FROM task_watch_events WHERE watch_id=?1 AND sequence IN (SELECT sequence FROM task_watch_events WHERE watch_id=?1 ORDER BY sequence DESC LIMIT -1 OFF...` | SEARCH task_watch_events USING INDEX task_watch_events_watch_sequence (watch_id=? AND sequence=?)<br>LIST SUBQUERY 1<br>SEARCH task_watch_events USING COVERING INDEX task_watch_events_watch_sequence (watch_id=?)<br>CORRELATED SCALAR SUBQUERY 2<br>SEARCH w USING INDEX sqlite_autoindex_task_watch_wakes_1 (wake_id=?) |
| `snapshot_notice_in` | `SELECT record_json FROM task_snapshot_changes WHERE attempt_id=?1 AND sequence=?2` | SEARCH task_snapshot_changes USING INDEX sqlite_autoindex_task_snapshot_changes_1 (attempt_id=? AND sequence=?) |
| `snapshot_notice_in` | `SELECT record_json FROM task_watches WHERE attempt_id=?1 AND state IN ('active','offline')` | SEARCH task_watches USING INDEX task_watches_attempt_state (attempt_id=? AND state=?) |
| `snapshot_notice_in` | `INSERT OR IGNORE INTO task_watch_events(watch_id,revision,event_key,event_json,thread_id,observed_ms) VALUES(?1,0,?2,?3,?4,?5)` |  |
| `task_watch_retire_agents` | `SELECT watch_id,thread_id FROM task_watches WHERE state IN ('terminal','cancelled','failed','paused') AND json_extract(record_json,'$.agent_until') IS NOT NU...` | SEARCH task_watches USING INDEX task_watches_agent_finished (due_ms<?) |
| `task_watch_retire_agents` | `DELETE FROM task_watch_events WHERE watch_id=?1` | SEARCH task_watch_events USING COVERING INDEX task_watch_events_watch_sequence (watch_id=?) |
| `task_watch_retire_agents` | `DELETE FROM task_watches WHERE watch_id=?1` | SEARCH task_watches USING INDEX sqlite_autoindex_task_watches_1 (watch_id=?)<br>SEARCH task_watch_events USING COVERING INDEX task_watch_events_watch_sequence (watch_id=?) |
| `task_watch_next_retirement_ms` | `SELECT min(due_ms) FROM task_watches WHERE state IN ('terminal','cancelled','failed','paused') AND json_extract(record_json,'$.agent_until') IS NOT NULL` | SEARCH task_watches USING INDEX task_watches_agent_finished |
| `task_watch_events_for` | `SELECT sequence,event_json FROM task_watch_events WHERE watch_id=?1 ORDER BY sequence DESC LIMIT ?2` | SEARCH task_watch_events USING INDEX task_watch_events_watch_sequence (watch_id=?) |
| `task_watch_agent_list` | `SELECT record_json FROM task_watches WHERE thread_id=?1 AND json_extract(record_json,'$.agent_until') IS NOT NULL AND state IN ('active','offline') ORDER BY ...` | SEARCH task_watches USING INDEX task_watches_agent_thread (thread_id=?) |
| `task_watch_agent_list` | `SELECT record_json FROM task_watches WHERE thread_id=?1 AND json_extract(record_json,'$.agent_until') IS NOT NULL AND state NOT IN ('active','offline') ORDER...` | SEARCH task_watches USING INDEX task_watches_agent_thread (thread_id=?) |
| `task_watch_agent_active` | `SELECT EXISTS(SELECT 1 FROM task_watches WHERE thread_id=?1 AND state IN ('active','offline') AND json_extract(record_json,'$.agent_until') IS NOT NULL)` | SCAN CONSTANT ROW<br>SCALAR SUBQUERY 1<br>SEARCH task_watches USING INDEX task_watches_agent_thread (thread_id=?) |
| `task_watch_agent_waiting_threads` | `SELECT DISTINCT thread_id FROM task_watches WHERE json_extract(record_json,'$.agent_until') IS NOT NULL AND state IN ('active','offline')` | **SCAN task_watches USING INDEX task_watches_agent_thread**<br>*Allowed:* startup seeding of the Waiting mirror, once per process; the partial index holds only agent watches, bounded per thread by AGENT_WATCH_RETENTION_MS |
| `task_watch_observe_native` | `UPDATE task_watches SET due_ms=?1,record_json=json_set(record_json,'$.due_ms',?1) WHERE watch_id=?2 AND revision=?3` | SEARCH task_watches USING INDEX sqlite_autoindex_task_watches_1 (watch_id=?) |
| `task_watch_event_head` | `SELECT coalesce(max(sequence),0) FROM task_watch_events` | SEARCH task_watch_events |
| `task_watch_latest_prompt` | `SELECT t.id,t.state FROM turns t JOIN threads th ON th.id=t.thread_id WHERE t.thread_id=?1 AND th.deleted_ms IS NULL AND t.delivery='prompt' ORDER BY t.creat...` | SEARCH th USING INDEX sqlite_autoindex_threads_1 (id=?)<br>SEARCH t USING INDEX turns_thread_delivery_created (thread_id=? AND delivery=?) |
| `task_watch_allowlist` | `SELECT users_json FROM task_watch_allowlist WHERE project_id=?1` | SEARCH task_watch_allowlist USING INDEX sqlite_autoindex_task_watch_allowlist_1 (project_id=?) |
| `task_watch_set_allowlist` | `INSERT INTO task_watch_allowlist(project_id,users_json) VALUES(?1,?2) ON CONFLICT(project_id) DO UPDATE SET users_json=excluded.users_json` |  |
| `task_watch_set_allowlist` | `SELECT record_json FROM task_watches WHERE json_extract(record_json,'$.project_id')=?1` | SEARCH task_watches USING INDEX task_watches_project (<expr>=?) |
| `task_watch_set_allowlist` | `UPDATE task_watch_events SET wake_state='cancelled' WHERE watch_id=?1 AND wake_state='pending'` | SEARCH task_watch_events USING INDEX task_watch_events_watch_state (watch_id=? AND wake_state=?) |
| `install_watch` | `SELECT watch_id FROM task_watches WHERE owner_key=?1 AND target_key=?2` | SEARCH task_watches USING INDEX sqlite_autoindex_task_watches_2 (owner_key=? AND target_key=?) |
| `install_watch` | `INSERT INTO task_watches(watch_id,attempt_id,thread_id,owner_key,target_key,record_json,revision,state,due_ms) VALUES(?1,?2,?3,?4,?5,?6,1,?7,?8)` |  |
| `install_watch` | `SELECT record_json FROM task_snapshot_changes WHERE attempt_id=?1 ORDER BY sequence` | SEARCH task_snapshot_changes USING INDEX sqlite_autoindex_task_snapshot_changes_1 (attempt_id=?) |
| `task_watch_review_for_attempt` | `SELECT record_json FROM task_watches WHERE thread_id=?1 AND attempt_id=?2 ORDER BY watch_id` | SEARCH task_watches USING INDEX task_watches_thread_attempt (thread_id=? AND attempt_id=?) |
| `task_watch_follow_snapshot` | `SELECT status_json FROM task_snapshot_heads WHERE attempt_id=?1` | SEARCH task_snapshot_heads USING INDEX sqlite_autoindex_task_snapshot_heads_1 (attempt_id=?) |
| `task_watch_follow_snapshot` | `SELECT record_json FROM task_issue_snapshots WHERE attempt_id=?1 AND sequence=?2` | SEARCH task_issue_snapshots USING INDEX sqlite_autoindex_task_issue_snapshots_1 (attempt_id=? AND sequence=?) |
| `task_watch_follow_snapshot` | `UPDATE task_watches SET owner_key=?2,target_key=?3 WHERE watch_id=?1` | SEARCH task_watches USING INDEX sqlite_autoindex_task_watches_1 (watch_id=?) |
| `task_watches_due` | `SELECT record_json FROM task_watches WHERE state IN ('active','offline') AND due_ms<=?1 ORDER BY due_ms,watch_id LIMIT 50` | SEARCH task_watches USING INDEX task_watches_due (due_ms<?) |
| `task_watch_observe` | `UPDATE task_watch_events SET wake_state='cancelled' WHERE watch_id=?1 AND event_key=?2 AND wake_state='pending'` | SEARCH task_watch_events USING INDEX task_watch_events_watch_state (watch_id=? AND wake_state=?) |
| `task_watch_observe` | `INSERT INTO task_watch_events(watch_id,revision,event_key,event_json,thread_id,observed_ms,wake_state) VALUES(?1,?2,?3,?4,?5,?6,?7)` |  |
| `task_watch_observe` | `UPDATE task_watch_events SET wake_state='cancelled' WHERE watch_id=?1 AND wake_state='pending'` | SEARCH task_watch_events USING INDEX task_watch_events_watch_state (watch_id=? AND wake_state=?) |
| `task_watch_failure` | `UPDATE task_watch_events SET wake_state='cancelled' WHERE watch_id=?1 AND wake_state='pending'` | SEARCH task_watch_events USING INDEX task_watch_events_watch_state (watch_id=? AND wake_state=?) |
| `task_watch_remove` | `UPDATE task_watch_events SET wake_state='cancelled' WHERE watch_id=?1 AND wake_state='pending'` | SEARCH task_watch_events USING INDEX task_watch_events_watch_state (watch_id=? AND wake_state=?) |
| `task_watches_remove_attempt` | `SELECT record_json FROM task_watches WHERE attempt_id=?1` | SEARCH task_watches USING INDEX task_watches_attempt_state (attempt_id=?) |
| `task_watches_remove_attempt` | `UPDATE task_watch_events SET wake_state='cancelled' WHERE watch_id=?1 AND wake_state='pending'` | SEARCH task_watch_events USING INDEX task_watch_events_watch_state (watch_id=? AND wake_state=?) |
| `task_watch_claim_wake` | `SELECT min(observed_ms) FROM task_watch_events WHERE thread_id=?1 AND wake_state='pending'` | SEARCH task_watch_events USING COVERING INDEX task_watch_events_pending_threads (wake_state=? AND thread_id=?) |
| `task_watch_claim_wake` | `SELECT count(*) FROM task_watch_wakes WHERE thread_id=?1 AND claimed_ms>?2` | SEARCH task_watch_wakes USING COVERING INDEX task_watch_wake_budget (thread_id=? AND claimed_ms>?) |
| `task_watch_claim_wake` | `SELECT EXISTS(SELECT 1 FROM task_watch_events WHERE thread_id=?1 AND wake_state='pending' AND json_extract(event_json,'$.native.needs_action')=1)` | SCAN CONSTANT ROW<br>SCALAR SUBQUERY 1<br>SEARCH task_watch_events USING INDEX task_watch_events_pending_threads (wake_state=? AND thread_id=?) |
| `task_watch_claim_wake` | `UPDATE task_watch_events SET wake_state='attention' WHERE thread_id=?1 AND wake_state='pending'` | SEARCH task_watch_events USING INDEX task_watch_events_pending_threads (wake_state=? AND thread_id=?) |
| `task_watch_claim_wake` | `SELECT count(*),min(claimed_ms) FROM task_watch_wakes WHERE thread_id=?1 AND claimed_ms>?2 AND urgent=1` | SEARCH task_watch_wakes USING INDEX task_watch_wake_budget (thread_id=? AND claimed_ms>?) |
| `task_watch_claim_wake` | `SELECT EXISTS(SELECT 1 FROM task_watch_events WHERE thread_id=?1 AND wake_state='pending' AND event_key LIKE 'policy:%')` | SCAN CONSTANT ROW<br>SCALAR SUBQUERY 1<br>SEARCH task_watch_events USING INDEX task_watch_events_pending_threads (wake_state=? AND thread_id=?) |
| `task_watch_claim_wake` | `UPDATE task_watch_events SET wake_state='attention' WHERE thread_id=?1 AND wake_state='pending' AND coalesce(json_extract(event_json,'$.native.needs_action')...` | SEARCH task_watch_events USING INDEX task_watch_events_pending_threads (wake_state=? AND thread_id=?) |
| `task_watch_claim_wake` | `UPDATE task_watch_events SET observed_ms=max(observed_ms,?2) WHERE thread_id=?1 AND wake_state='pending'` | SEARCH task_watch_events USING INDEX task_watch_events_pending_threads (wake_state=? AND thread_id=?) |
| `task_watch_claim_wake` | `SELECT sequence,event_json FROM task_watch_events WHERE thread_id=?1 AND wake_state='pending' ORDER BY sequence LIMIT 128` | SEARCH task_watch_events USING INDEX task_watch_events_pending_threads (wake_state=? AND thread_id=?)<br>**USE TEMP B-TREE FOR ORDER BY**<br>*Allowed:* one thread's pending watch events; measured |
| `task_watch_claim_wake` | `INSERT INTO task_watch_wakes(wake_id,thread_id,claimed_ms,last_sequence,state,urgent) VALUES(?1,?2,?3,?4,'claimed',?5)` |  |
| `task_watch_claim_wake` | `DELETE FROM task_watch_wakes WHERE thread_id=?1 AND claimed_ms<?2 AND state<>'claimed'` | SEARCH task_watch_wakes USING INDEX task_watch_wake_budget (thread_id=? AND claimed_ms<?) |
| `task_watch_claim_wake` | `UPDATE task_watch_events SET wake_state='claimed',wake_id=?3 WHERE thread_id=?1 AND wake_state='pending' AND sequence<=?2` | SEARCH task_watch_events USING INDEX task_watch_events_pending_threads (wake_state=? AND thread_id=?) |
| `task_watch_claim_wake` | `UPDATE task_watch_events SET wake_state='attention' WHERE thread_id=?1 AND wake_state='pending' AND json_extract(event_json,'$.native') IS NULL` | SEARCH task_watch_events USING INDEX task_watch_events_pending_threads (wake_state=? AND thread_id=?) |
| `task_watch_finish_wake` | `UPDATE task_watch_wakes SET state=?1 WHERE wake_id=?2 AND state='claimed'` | SEARCH task_watch_wakes USING INDEX sqlite_autoindex_task_watch_wakes_1 (wake_id=?) |
| `task_watch_finish_wake` | `UPDATE task_watch_events SET wake_state='attention' WHERE wake_id=?1 AND wake_state='claimed'` | SEARCH task_watch_events USING INDEX task_watch_events_pending_threads (wake_state=?) |
| `task_watch_recover_wakes` | `UPDATE task_watch_events SET wake_state='attention' WHERE wake_id IN (SELECT wake_id FROM task_watch_wakes WHERE state='claimed')` | **SCAN task_watch_events**<br>LIST SUBQUERY 1<br>**SCAN task_watch_wakes**<br>CREATE BLOOM FILTER<br>*Allowed:* startup recovery of claimed wakes |
| `task_watch_recover_wakes` | `UPDATE task_watch_wakes SET state='unknown' WHERE state='claimed'` | **SCAN task_watch_wakes**<br>*Allowed:* startup recovery of claimed wakes |
| `task_watch_pending_threads` | `SELECT DISTINCT thread_id FROM task_watch_events WHERE wake_state='pending' AND thread_id>?2 AND observed_ms<=?1 ORDER BY thread_id LIMIT 50` | SEARCH task_watch_events USING COVERING INDEX task_watch_events_pending_threads (wake_state=? AND thread_id>?) |
| `task_watch_pending_threads` | `SELECT DISTINCT thread_id FROM task_watch_events WHERE wake_state='pending' AND thread_id IS NOT NULL AND observed_ms<=?1 ORDER BY thread_id LIMIT 50` | SEARCH task_watch_events USING COVERING INDEX task_watch_events_pending_threads (wake_state=? AND thread_id>?) |
| `task_watch_next_pending_ms` | `SELECT min(observed_ms) FROM task_watch_events WHERE wake_state='pending' AND thread_id IS NOT NULL` | SEARCH task_watch_events USING COVERING INDEX task_watch_events_pending_threads (wake_state=? AND thread_id>?) |
| `task_watch_control` | `UPDATE task_watch_events SET wake_state='cancelled' WHERE watch_id=?1 AND wake_state='pending'` | SEARCH task_watch_events USING INDEX task_watch_events_watch_state (watch_id=? AND wake_state=?) |
| `task_watch_recover_validating` | `SELECT record_json FROM task_watches WHERE state='validating'` | **SCAN task_watches USING INDEX task_watches_validating**<br>*Allowed:* startup recovery; the partial index holds only validating watches |
| `task_watch_cancel_thread` | `SELECT record_json FROM task_watches WHERE thread_id=?1` | SEARCH task_watches USING INDEX task_watches_thread_attempt (thread_id=?) |
| `task_watch_cancel_thread` | `UPDATE task_watch_events SET wake_state='cancelled' WHERE thread_id=?1 AND wake_state='pending'` | SEARCH task_watch_events USING INDEX task_watch_events_pending_threads (wake_state=? AND thread_id=?) |
| `task_watch_summaries` | `SELECT record_json,(SELECT count(*) FROM task_watch_events e WHERE e.watch_id=w.watch_id AND wake_state='pending'),(SELECT count(*) FROM task_watch_events e ...` | SEARCH w USING INDEX task_watches_thread_attempt (thread_id=?)<br>CORRELATED SCALAR SUBQUERY 1<br>SEARCH e USING COVERING INDEX task_watch_events_watch_state (watch_id=? AND wake_state=?)<br>CORRELATED SCALAR SUBQUERY 2<br>SEARCH e USING COVERING INDEX task_watch_events_watch_state (watch_id=? AND wake_state=?)<br>**USE TEMP B-TREE FOR ORDER BY**<br>*Allowed:* one thread's watches; measured |
| `task_watch_consumer_cursor` | `SELECT sequence FROM task_watch_consumers WHERE consumer=?1` | SEARCH task_watch_consumers USING INDEX sqlite_autoindex_task_watch_consumers_1 (consumer=?) |
| `task_watch_ack` | `SELECT coalesce(max(sequence),0) FROM task_watch_events` | SEARCH task_watch_events |
| `task_watch_ack` | `INSERT OR IGNORE INTO task_watch_consumers(consumer,sequence) VALUES(?1,0)` |  |
| `task_watch_ack` | `UPDATE task_watch_consumers SET sequence=?1 WHERE consumer=?2 AND sequence=?3` | SEARCH task_watch_consumers USING INDEX sqlite_autoindex_task_watch_consumers_1 (consumer=?) |
<!-- core-inventory:end -->

### Gateway

<!-- gateway-inventory:begin -->
#### `noli-gateway/src/images/media.rs`

| Site | Statement | Plan |
| --- | --- | --- |
| `reconcile` | `SELECT 1 FROM image_media WHERE id=?1` | SEARCH image_media USING COVERING INDEX sqlite_autoindex_image_media_1 (id=?) |
| `reconcile` | `SELECT id FROM image_media` | **SCAN image_media USING COVERING INDEX image_media_retention**<br>*Allowed:* startup reconciliation of stored media with their files |
| `reconcile` | `DELETE FROM image_media WHERE id=?1` | SEARCH image_media USING INDEX sqlite_autoindex_image_media_1 (id=?) |
| `make_room` | `SELECT id FROM image_media WHERE expires_ms<=?1` | SEARCH image_media USING INDEX image_media_expiry (expires_ms<?) |
| `make_room` | `SELECT count(*),COALESCE(SUM(byte_len),0) FROM image_media WHERE expires_ms>?1` | SEARCH image_media USING INDEX image_media_expiry (expires_ms>?) |
| `make_room` | `SELECT id,byte_len FROM image_media WHERE expires_ms>?1 ORDER BY created_ms,id` | **SCAN image_media USING INDEX image_media_retention**<br>*Allowed:* the byte-capped media store, evicted oldest first |
| `make_room` | `DELETE FROM image_media WHERE id=?1` | SEARCH image_media USING INDEX sqlite_autoindex_image_media_1 (id=?) |
| `put_locked` | `INSERT INTO image_media(id,request_id,attempt_id,media_type,byte_len,created_ms,expires_ms) VALUES (?1,?2,?3,?4,?5,?6,?7)` |  |
| `get` | `SELECT byte_len FROM image_media WHERE id=?1 AND request_id=?2 AND expires_ms>?3` | SEARCH image_media USING INDEX sqlite_autoindex_image_media_1 (id=?) |

#### `noli-gateway/src/ledger/aggregate.rs`

| Site | Statement | Plan |
| --- | --- | --- |
| `threads` | `SELECT thread_id,totals_json FROM usage_thread_totals ORDER BY thread_id` | **SCAN usage_thread_totals USING INDEX sqlite_autoindex_usage_thread_totals_1**<br>*Allowed:* usage read (#286): the per-thread totals projection itself |
| `thread_changes` | `SELECT c.thread_id,c.seq,t.totals_json FROM usage_thread_changes c LEFT JOIN usage_thread_totals t ON t.thread_id=c.thread_id WHERE c.seq>?1 ORDER BY c.seq` | SEARCH c USING INDEX usage_thread_changes_seq (seq>?)<br>SEARCH t USING INDEX sqlite_autoindex_usage_thread_totals_1 (thread_id=?) LEFT-JOIN |
| `projected_bundles` | `SELECT hour_ms FROM usage_hour_dirty WHERE hour_ms>=?1 AND hour_ms<?2 ORDER BY hour_ms` | SEARCH usage_hour_dirty USING PRIMARY KEY (hour_ms>? AND hour_ms<?) |
| `projected_bundles` | `SELECT hour_ms FROM usage_hour_raw WHERE hour_ms>=?1 AND hour_ms<?2 ORDER BY hour_ms` | SEARCH usage_hour_raw USING PRIMARY KEY (hour_ms>? AND hour_ms<?) |
| `projected_bundles` | `SELECT hour_ms,fleet,machine,key,totals,last_ms FROM usage_hour_projection WHERE hour_ms>=?1 AND hour_ms<?2` | SEARCH usage_hour_projection USING PRIMARY KEY (hour_ms>? AND hour_ms<?) |
| `projected_bundles` | `SELECT label FROM accounts WHERE id=?1` | SEARCH accounts USING INDEX sqlite_autoindex_accounts_1 (id=?) |
| `plan_refold` | `SELECT hour_ms,generation FROM usage_hour_dirty WHERE hour_ms<=?1 ORDER BY hour_ms LIMIT ?2` | SEARCH usage_hour_dirty USING PRIMARY KEY (hour_ms<?) |
| `plan_refold` | `SELECT EXISTS(SELECT 1 FROM usage_hour_dirty WHERE hour_ms>?1)` | SCAN CONSTANT ROW<br>SCALAR SUBQUERY 1<br>SEARCH usage_hour_dirty USING PRIMARY KEY (hour_ms>?) |
| `plan_refold` | `SELECT fleet,key,machine,totals,last_ms FROM usage_hour_projection WHERE hour_ms=?1` | SEARCH usage_hour_projection USING PRIMARY KEY (hour_ms=?) |
| `commit_refold` | `SELECT generation FROM usage_hour_dirty WHERE hour_ms=?1` | SEARCH usage_hour_dirty USING PRIMARY KEY (hour_ms=?) |
| `commit_refold` | `DELETE FROM usage_hour_projection WHERE hour_ms=?1 AND fleet=?2 AND key=?3` | SEARCH usage_hour_projection USING PRIMARY KEY (hour_ms=? AND fleet=? AND key=?) |
| `commit_refold` | `INSERT INTO usage_hour_projection(hour_ms,fleet,machine,key,totals,last_ms) VALUES (?1,?2,?3,?4,?5,?6) ON CONFLICT(hour_ms,fleet,key) DO UPDATE SET machine=e...` |  |
| `commit_refold` | `INSERT INTO usage_hour_raw(hour_ms) VALUES (?1) ON CONFLICT(hour_ms) DO NOTHING` |  |
| `commit_refold` | `DELETE FROM usage_hour_raw WHERE hour_ms=?1` | SEARCH usage_hour_raw USING PRIMARY KEY (hour_ms=?) |
| `commit_refold` | `DELETE FROM usage_hour_dirty WHERE hour_ms=?1` | SEARCH usage_hour_dirty USING PRIMARY KEY (hour_ms=?) |
| `commit_refold` | `SELECT EXISTS(SELECT 1 FROM usage_hour_dirty WHERE hour_ms>?1)` | SCAN CONSTANT ROW<br>SCALAR SUBQUERY 1<br>SEARCH usage_hour_dirty USING PRIMARY KEY (hour_ms>?) |
| `initialize_projection` | `SELECT local_machine FROM usage_projection_meta WHERE singleton=1` | SEARCH usage_projection_meta USING INTEGER PRIMARY KEY (rowid=?) |
| `initialize_projection` | `DELETE FROM usage_caller_requests` |  |
| `initialize_projection` | `DELETE FROM usage_thread_totals` | **SCAN usage_thread_totals**<br>*Allowed:* usage projection rebuild (#286) |
| `initialize_projection` | `INSERT INTO usage_projection_meta(singleton,local_machine) VALUES (1,?1) ON CONFLICT(singleton) DO UPDATE SET local_machine=excluded.local_machine` |  |
| `save_projection` | `INSERT INTO usage_caller_requests(request_id,thread_id,origin,local_ledger,created_ms,totals_json) VALUES (?1,?2,?3,?4,?5,?6) ON CONFLICT(request_id) DO UPDA...` |  |
| `refresh_caller_request` | `SELECT local_machine FROM usage_projection_meta WHERE singleton=1` | SEARCH usage_projection_meta USING INTEGER PRIMARY KEY (rowid=?) |
| `refresh_caller_request` | `SELECT thread_id,origin,local_ledger,totals_json FROM usage_caller_requests WHERE request_id=?1` | SEARCH usage_caller_requests USING INDEX sqlite_autoindex_usage_caller_requests_1 (request_id=?) |
| `refresh_caller_request` | `SELECT EXISTS(SELECT 1 FROM requests WHERE id=?1)` | SCAN CONSTANT ROW<br>SCALAR SUBQUERY 1<br>SEARCH requests USING COVERING INDEX sqlite_autoindex_requests_1 (id=?) |
| `refresh_caller_request` | `SELECT EXISTS(SELECT 1 FROM fleet_attempts WHERE origin=?1 AND usage_request_id=?2) OR EXISTS(SELECT 1 FROM fleet_requests WHERE origin=?1 AND request_id=?2 ...` | SCAN CONSTANT ROW<br>SCALAR SUBQUERY 1<br>SEARCH fleet_attempts USING COVERING INDEX fleet_attempts_usage_request (usage_request_id=? AND origin=?)<br>SCALAR SUBQUERY 2<br>SEARCH fleet_requests USING PRIMARY KEY (origin=? AND request_id=?) |
| `refresh_caller_request` | `DELETE FROM usage_caller_requests WHERE request_id=?1` | SEARCH usage_caller_requests USING INDEX sqlite_autoindex_usage_caller_requests_1 (request_id=?) |
| `refresh_thread` | `SELECT totals_json FROM usage_caller_requests WHERE thread_id=?1 ORDER BY local_ledger DESC,CASE WHEN local_ledger=1 THEN created_ms END,CASE WHEN local_ledg...` | SEARCH usage_caller_requests USING INDEX usage_caller_thread (thread_id=?)<br>**USE TEMP B-TREE FOR ORDER BY**<br>*Allowed:* usage read (#286): one changed thread's requests |
| `save_thread` | `DELETE FROM usage_thread_totals WHERE thread_id=?1` | SEARCH usage_thread_totals USING INDEX sqlite_autoindex_usage_thread_totals_1 (thread_id=?) |
| `save_thread` | `INSERT INTO usage_thread_totals(thread_id,totals_json,overflowed) VALUES (?1,?2,?3) ON CONFLICT(thread_id) DO UPDATE SET totals_json=excluded.totals_json,ove...` |  |
| `update_thread` | `SELECT totals_json,overflowed FROM usage_thread_totals WHERE thread_id=?1` | SEARCH usage_thread_totals USING INDEX sqlite_autoindex_usage_thread_totals_1 (thread_id=?) |
| `load_rollups` | `SELECT dimensions,totals,hour_ms,'hour' FROM fleet_usage_hourly WHERE hour_ms>=?1 AND hour_ms<?2 UNION ALL SELECT dimensions,totals,day_ms,'day' FROM fleet_u...` | COMPOUND QUERY<br>LEFT-MOST SUBQUERY<br>SEARCH fleet_usage_hourly USING PRIMARY KEY (hour_ms>? AND hour_ms<?)<br>UNION ALL<br>SEARCH fleet_usage_daily USING PRIMARY KEY (day_ms>? AND day_ms<?) |
| `load_rollups` | `SELECT dimensions,totals,hour_ms,'hour' FROM usage_hourly WHERE hour_ms>=?1 AND hour_ms<?2 UNION ALL SELECT dimensions,totals,day_ms,'day' FROM usage_daily W...` | COMPOUND QUERY<br>LEFT-MOST SUBQUERY<br>SEARCH usage_hourly USING INDEX sqlite_autoindex_usage_hourly_1 (hour_ms>? AND hour_ms<?)<br>UNION ALL<br>SEARCH usage_daily USING INDEX sqlite_autoindex_usage_daily_1 (day_ms>? AND day_ms<?) |
| `load_rollups` | `SELECT label FROM accounts WHERE id=?1` | SEARCH accounts USING INDEX sqlite_autoindex_accounts_1 (id=?) |
| `load_requests_matching` | `SELECT r.id,r.origin_machine,r.project_id,r.fleet_project_id,r.thread_id,r.task_id,r.component,r.created_ms,r.status,COALESCE(r.resolved_model,r.requested_mo...` | SEARCH a USING INDEX attempts_response (upstream_response_id=?)<br>LIST SUBQUERY 1<br>SCAN json_each VIRTUAL TABLE INDEX 1:<br>SEARCH r USING INDEX sqlite_autoindex_requests_1 (id=?)<br>SEARCH ac USING INDEX sqlite_autoindex_accounts_1 (id=?) LEFT-JOIN<br>**USE TEMP B-TREE FOR ORDER BY**<br>*Allowed:* message usage read (#286): one thread's requested responses |
| `load_requests_matching` | `SELECT r.id,r.origin_machine,r.project_id,r.fleet_project_id,r.thread_id,r.task_id,r.component,r.created_ms,r.status,COALESCE(r.resolved_model,r.requested_mo...` | SEARCH r USING INDEX sqlite_autoindex_requests_1 (id=?)<br>SEARCH a USING INDEX sqlite_autoindex_attempts_2 (request_id=?) LEFT-JOIN<br>SEARCH ac USING INDEX sqlite_autoindex_accounts_1 (id=?) LEFT-JOIN |
| `load_requests_matching` | `SELECT r.id,r.origin_machine,r.project_id,r.fleet_project_id,r.thread_id,r.task_id,r.component,r.created_ms,r.status,COALESCE(r.resolved_model,r.requested_mo...` | SEARCH r USING INDEX requests_created (created_ms>? AND created_ms<?)<br>SEARCH a USING INDEX sqlite_autoindex_attempts_2 (request_id=?) LEFT-JOIN<br>SEARCH ac USING INDEX sqlite_autoindex_accounts_1 (id=?) LEFT-JOIN |
| `load_requests_matching` | `SELECT r.id,r.origin_machine,r.project_id,r.fleet_project_id,r.thread_id,r.task_id,r.component,r.created_ms,r.status,COALESCE(r.resolved_model,r.requested_mo...` | SEARCH r USING INDEX requests_created (created_ms>? AND created_ms<?)<br>SEARCH a USING INDEX sqlite_autoindex_attempts_2 (request_id=?) LEFT-JOIN<br>SEARCH ac USING INDEX sqlite_autoindex_accounts_1 (id=?) LEFT-JOIN |

#### `noli-gateway/src/ledger/claude_responses.rs`

| Site | Statement | Plan |
| --- | --- | --- |
| `record_claude_response` | `INSERT INTO claude_response_ids(message_id,request_id,conversation,created_ms) VALUES (?1,?2,?3,?4) ON CONFLICT(message_id) DO NOTHING` |  |
| `record_claude_response` | `DELETE FROM claude_response_ids WHERE conversation=?1 AND message_id NOT IN (SELECT message_id FROM claude_response_ids WHERE conversation=?1 ORDER BY create...` | SEARCH claude_response_ids USING INDEX claude_response_ids_conversation (conversation=?)<br>LIST SUBQUERY 1<br>SEARCH claude_response_ids USING COVERING INDEX claude_response_ids_conversation (conversation=?)<br>CREATE BLOOM FILTER |
| `record_claude_response` | `DELETE FROM claude_response_ids WHERE created_ms < ?1` | SEARCH claude_response_ids USING INDEX claude_response_ids_created (created_ms<?) |
| `claude_request_for` | `SELECT request_id FROM claude_response_ids WHERE message_id=?1 AND conversation=?2 AND created_ms >= ?3` | SEARCH claude_response_ids USING PRIMARY KEY (message_id=?) |

#### `noli-gateway/src/ledger/record.rs`

| Site | Statement | Plan |
| --- | --- | --- |
| `begin_request` | `INSERT INTO requests (id, origin_machine, caller_kind, thread_id, binding_id, native_session_id, subagent_hint, component, task_id, project_id, fleet_project...` | SEARCH attempts USING COVERING INDEX sqlite_autoindex_attempts_2 (request_id=?) |
| `begin_attempt` | `SELECT EXISTS(SELECT 1 FROM requests WHERE id = ?1 AND status = 'open')` | SCAN CONSTANT ROW<br>SCALAR SUBQUERY 1<br>SEARCH requests USING INDEX sqlite_autoindex_requests_1 (id=?) |
| `begin_attempt` | `INSERT INTO attempts (id, request_id, n, account_id, provider, upstream_model, channel, upstream_protocol, route_reason, status, started_ms, injected_tools_j...` |  |
| `begin_attempt` | `UPDATE attempts SET price_card_id = ?2, cost_kind = ?3 WHERE id = ?1` | SEARCH attempts USING INDEX sqlite_autoindex_attempts_1 (id=?) |
| `finish_attempt` | `SELECT request_id FROM attempts WHERE id=?1` | SEARCH attempts USING INDEX sqlite_autoindex_attempts_1 (id=?) |
| `finish_request` | `SELECT EXISTS(SELECT 1 FROM attempts WHERE request_id = ?1 AND status = 'open')` | SCAN CONSTANT ROW<br>SCALAR SUBQUERY 1<br>SEARCH attempts USING INDEX sqlite_autoindex_attempts_2 (request_id=?) |
| `finish_request` | `UPDATE requests SET status = ?2, resolved_model = COALESCE(?3, resolved_model), first_byte_ms = ?4, finished_ms = ?5 WHERE id = ?1 AND status = 'open'` | SEARCH requests USING INDEX sqlite_autoindex_requests_1 (id=?) |
| `finish_attempt` | `SELECT price_card_id, channel FROM attempts WHERE id = ?1 AND status = 'open'` | SEARCH attempts USING INDEX sqlite_autoindex_attempts_1 (id=?) |
| `finish_attempt` | `SELECT card_json FROM price_cards WHERE id = ?1` | SEARCH price_cards USING INDEX sqlite_autoindex_price_cards_1 (id=?) |
| `finish_attempt` | `UPDATE attempts SET status = ?2, http_status = ?3, error_class = ?4, retry_after_ms = ?5, upstream_response_id = ?6, first_byte_ms = ?7, finished_ms = ?8, in...` | SEARCH attempts USING INDEX sqlite_autoindex_attempts_1 (id=?) |

#### `noli-gateway/src/ledger/recovery.rs`

| Site | Statement | Plan |
| --- | --- | --- |
| `recover` | `SELECT id FROM requests WHERE status='open'` | **SCAN requests**<br>*Allowed:* startup recovery of interrupted requests |
| `recover` | `SELECT id FROM attempts WHERE status='open'` | **SCAN attempts**<br>*Allowed:* startup recovery of interrupted attempts |
| `recover` | `UPDATE attempts SET status = 'interrupted', finished_ms = ?1, failure_json = ?2 WHERE status = 'open'` | **SCAN attempts**<br>*Allowed:* startup recovery |
| `recover` | `UPDATE requests SET status = 'interrupted', finished_ms = ?1 WHERE status = 'open'` | **SCAN requests**<br>*Allowed:* startup recovery |

#### `noli-gateway/src/ledger/retention.rs`

| Site | Statement | Plan |
| --- | --- | --- |
| `retain_usage` | `SELECT id FROM requests WHERE finished_ms<?1 AND status!='open' AND NOT EXISTS(SELECT 1 FROM attempts a WHERE a.request_id=requests.id AND a.status='open') O...` | SEARCH requests USING INDEX requests_retention (finished_ms<?)<br>CORRELATED SCALAR SUBQUERY 1<br>SEARCH a USING INDEX sqlite_autoindex_attempts_2 (request_id=?) |
| `retain_usage` | `SELECT created_ms FROM requests WHERE id=?1` | SEARCH requests USING INDEX sqlite_autoindex_requests_1 (id=?) |
| `retain_usage` | `DELETE FROM attempts WHERE request_id=?1` | SEARCH attempts USING COVERING INDEX sqlite_autoindex_attempts_2 (request_id=?) |
| `retain_usage` | `DELETE FROM requests WHERE id=?1` | SEARCH requests USING INDEX sqlite_autoindex_requests_1 (id=?)<br>SEARCH attempts USING COVERING INDEX sqlite_autoindex_attempts_2 (request_id=?) |
| `retain_usage` | `SELECT origin,request_id FROM fleet_requests r WHERE compacted=0 AND usage_finished_ms<?1 AND usage_attempts=(SELECT COUNT(*) FROM fleet_attempts a WHERE a.o...` | SEARCH r USING INDEX fleet_requests_finished (usage_finished_ms<?)<br>CORRELATED SCALAR SUBQUERY 1<br>SEARCH a USING COVERING INDEX fleet_attempts_usage_request (usage_request_id=? AND origin=?) |
| `retain_usage` | `DELETE FROM fleet_attempts WHERE origin=?1 AND usage_request_id=?2` | SEARCH fleet_attempts USING PRIMARY KEY (origin=?)<br>SEARCH fleet_attempt_prices USING PRIMARY KEY (origin=? AND attempt_id=?) |
| `retain_usage` | `INSERT INTO fleet_requests(origin,request_id,seq,payload_json,compacted) VALUES (?1,?2,0,NULL,1) ON CONFLICT(origin,request_id) DO UPDATE SET payload_json=NU...` |  |
| `retain_usage` | `SELECT hour_ms,dimensions,totals,0 FROM usage_hourly WHERE hour_ms<?1 UNION ALL SELECT hour_ms,dimensions,totals,1 FROM fleet_usage_hourly WHERE hour_ms<?1 O...` | MERGE (UNION ALL)<br>LEFT<br>SEARCH usage_hourly USING INDEX sqlite_autoindex_usage_hourly_1 (hour_ms<?)<br>RIGHT<br>SEARCH fleet_usage_hourly USING PRIMARY KEY (hour_ms<?) |
| `retain_usage` | `DELETE FROM fleet_usage_hourly WHERE hour_ms=?1 AND dimensions=?2` | SEARCH fleet_usage_hourly USING PRIMARY KEY (hour_ms=? AND dimensions=?) |
| `retain_usage` | `DELETE FROM usage_hourly WHERE hour_ms=?1 AND dimensions=?2` | SEARCH usage_hourly USING INDEX sqlite_autoindex_usage_hourly_1 (hour_ms=? AND dimensions=?) |
| `save` | `SELECT totals FROM usage_hourly WHERE hour_ms=?1 AND dimensions=?2` | SEARCH usage_hourly USING INDEX sqlite_autoindex_usage_hourly_1 (hour_ms=? AND dimensions=?) |
| `save` | `INSERT INTO usage_hourly(hour_ms,dimensions,totals) VALUES (?1,?2,?3) ON CONFLICT(hour_ms,dimensions) DO UPDATE SET totals=excluded.totals` |  |
| `save` | `SELECT totals FROM usage_daily WHERE day_ms=?1 AND dimensions=?2` | SEARCH usage_daily USING INDEX sqlite_autoindex_usage_daily_1 (day_ms=? AND dimensions=?) |
| `save` | `INSERT INTO usage_daily(day_ms,dimensions,totals) VALUES (?1,?2,?3) ON CONFLICT(day_ms,dimensions) DO UPDATE SET totals=excluded.totals` |  |
| `save` | `SELECT totals FROM fleet_usage_hourly WHERE hour_ms=?1 AND dimensions=?2` | SEARCH fleet_usage_hourly USING PRIMARY KEY (hour_ms=? AND dimensions=?) |
| `save` | `INSERT INTO fleet_usage_hourly(hour_ms,dimensions,totals) VALUES (?1,?2,?3) ON CONFLICT(hour_ms,dimensions) DO UPDATE SET totals=excluded.totals` |  |
| `save` | `SELECT totals FROM fleet_usage_daily WHERE day_ms=?1 AND dimensions=?2` | SEARCH fleet_usage_daily USING PRIMARY KEY (day_ms=? AND dimensions=?) |
| `save` | `INSERT INTO fleet_usage_daily(day_ms,dimensions,totals) VALUES (?1,?2,?3) ON CONFLICT(day_ms,dimensions) DO UPDATE SET totals=excluded.totals` |  |

#### `noli-gateway/src/ledger/store.rs`

| Site | Statement | Plan |
| --- | --- | --- |
| `reasoning_needs_write` | `SELECT caller_fingerprint,origin_json,poisoned,created_ms FROM reasoning_provenance WHERE fingerprint=?1` | SEARCH reasoning_provenance USING PRIMARY KEY (fingerprint=?) |
| `read_reasoning` | `SELECT caller_fingerprint, origin_json, poisoned, created_ms FROM reasoning_provenance WHERE fingerprint=?1` | SEARCH reasoning_provenance USING PRIMARY KEY (fingerprint=?) |
| `load_replica_inputs` | `SELECT journal,grants,secrets,telemetry,outbox FROM replica_input_revision WHERE singleton=1` | SEARCH replica_input_revision USING INTEGER PRIMARY KEY (rowid=?) |
| `open` | `SELECT count(*) FROM policies` | **SCAN policies USING COVERING INDEX sqlite_autoindex_policies_1**<br>*Allowed:* store open; one row per policy profile |
| `open` | `INSERT INTO policies (id, revision, policy_json) VALUES (?1, 0, ?2)` |  |
| `open` | `SELECT id FROM attempts WHERE status = 'open'` | **SCAN attempts**<br>*Allowed:* store open, before admission |
| `remember_reasoning` | `INSERT INTO reasoning_provenance(fingerprint,caller_fingerprint,origin_json,created_ms) VALUES (?1,?2,?3,?4) ON CONFLICT(fingerprint) DO UPDATE SET poisoned=...` |  |
| `remember_reasoning` | `SELECT poisoned FROM reasoning_provenance WHERE fingerprint=?1` | SEARCH reasoning_provenance USING PRIMARY KEY (fingerprint=?) |
| `renew_reasoning` | `UPDATE reasoning_provenance SET created_ms=?4 WHERE fingerprint=?1 AND caller_fingerprint=?2 AND origin_json=?3 AND poisoned=0 AND created_ms<?4-86400000` | SEARCH reasoning_provenance USING PRIMARY KEY (fingerprint=?) |
| `prune_reasoning` | `DELETE FROM reasoning_provenance WHERE poisoned=0 AND created_ms<?1` | SEARCH reasoning_provenance USING INDEX reasoning_provenance_retention (created_ms<?) |
| `attempt_usage` | `SELECT input, input_quality, output, output_quality, cache_read, cache_read_quality, cache_write, cache_write_quality, cache_write_5m, cache_write_5m_quality...` | SEARCH attempts USING INDEX sqlite_autoindex_attempts_1 (id=?) |
| `catalog_snapshot` | `SELECT fetched_ms, ok, last_good_ms, models_json FROM catalog_snapshots WHERE account_id = ?1` | SEARCH catalog_snapshots USING INDEX sqlite_autoindex_catalog_snapshots_1 (account_id=?) |
| `save_catalog_snapshot_guarded` | `SELECT models_json FROM catalog_snapshots WHERE account_id=?1` | SEARCH catalog_snapshots USING INDEX sqlite_autoindex_catalog_snapshots_1 (account_id=?) |
| `save_catalog_snapshot_guarded` | `UPDATE catalog_snapshots SET fetched_ms=?2,ok=?3,last_good_ms=CASE WHEN ?3 THEN ?2 ELSE last_good_ms END WHERE account_id=?1 AND ?2>=fetched_ms AND (?2!=fetc...` | SEARCH catalog_snapshots USING INDEX sqlite_autoindex_catalog_snapshots_1 (account_id=?) |
| `save_catalog_snapshot_guarded` | `INSERT INTO catalog_snapshots (account_id,fetched_ms,ok,last_good_ms,models_json) VALUES (?1,?2,?3,?4,?5) ON CONFLICT(account_id) DO UPDATE SET fetched_ms=ex...` |  |
| `set_policy` | `UPDATE policies SET revision = ?1, policy_json = ?2 WHERE id = ?3` | SEARCH policies USING INDEX sqlite_autoindex_policies_1 (id=?) |
| `observe_account_plan_fenced` | `INSERT INTO quota_account_metadata(account_id,plan,observed_ms) VALUES (?1,?2,?3) ON CONFLICT(account_id) DO UPDATE SET plan=excluded.plan,observed_ms=exclud...` |  |
| `observe_account_plan_fenced` | `UPDATE accounts SET plan=?2 WHERE id=?1` | SEARCH accounts USING INDEX sqlite_autoindex_accounts_1 (id=?) |
| `upsert_permitted` | `INSERT INTO accounts (id, family, channel_json, label, plan, secret_ref, state, origin_machine, sync_scope, created_ms, updated_ms) VALUES (?1, ?2, ?3, ?4, ?...` | SEARCH quota_model_window_absence USING COVERING INDEX sqlite_autoindex_quota_model_window_absence_1 (account_id=?)<br>SEARCH quota_observation_history USING COVERING INDEX quota_history_read (account_id=?)<br>SEARCH quota_observations USING COVERING INDEX sqlite_autoindex_quota_observations_1 (account_id=?)<br>SEARCH quota_unified_observations USING COVERING INDEX sqlite_autoindex_quota_unified_observations_1 (account_id=?)<br>SEARCH anthropic_control_plane USING COVERING INDEX sqlite_autoindex_anthropic_control_plane_1 (account_id=?)<br>SEARCH gateway_telemetry_capabilities USING COVERING INDEX sqlite_autoindex_gateway_telemetry_capabilities_1 (account_id=?)<br>SEARCH quota_recovery USING COVERING INDEX sqlite_autoindex_quota_recovery_1 (account_id=?)<br>SEARCH quota_window_absence USING COVERING INDEX sqlite_autoindex_quota_window_absence_1 (account_id=?)<br>SEARCH quota_account_metadata USING COVERING INDEX sqlite_autoindex_quota_account_metadata_1 (account_id=?)<br>SEARCH quota_credit_observations USING COVERING INDEX sqlite_autoindex_quota_credit_observations_1 (account_id=?)<br>SEARCH catalog_snapshots USING COVERING INDEX sqlite_autoindex_catalog_snapshots_1 (account_id=?) |
| `upsert_permitted` | `INSERT INTO usage_account_identity(account_id,provider,email,label) VALUES (?1,?2,?3,?4) ON CONFLICT(account_id) DO UPDATE SET provider=excluded.provider,ema...` |  |
| `remove` | `DELETE FROM accounts WHERE id = ?1` | SEARCH accounts USING INDEX sqlite_autoindex_accounts_1 (id=?)<br>SEARCH quota_model_window_absence USING COVERING INDEX sqlite_autoindex_quota_model_window_absence_1 (account_id=?)<br>SEARCH quota_observation_history USING COVERING INDEX quota_history_read (account_id=?)<br>SEARCH quota_observations USING COVERING INDEX sqlite_autoindex_quota_observations_1 (account_id=?)<br>SEARCH quota_unified_observations USING COVERING INDEX sqlite_autoindex_quota_unified_observations_1 (account_id=?)<br>SEARCH anthropic_control_plane USING COVERING INDEX sqlite_autoindex_anthropic_control_plane_1 (account_id=?)<br>SEARCH gateway_telemetry_capabilities USING COVERING INDEX sqlite_autoindex_gateway_telemetry_capabilities_1 (account_id=?)<br>SEARCH quota_recovery USING COVERING INDEX sqlite_autoindex_quota_recovery_1 (account_id=?)<br>SEARCH quota_window_absence USING COVERING INDEX sqlite_autoindex_quota_window_absence_1 (account_id=?)<br>SEARCH quota_account_metadata USING COVERING INDEX sqlite_autoindex_quota_account_metadata_1 (account_id=?)<br>SEARCH quota_credit_observations USING COVERING INDEX sqlite_autoindex_quota_credit_observations_1 (account_id=?)<br>SEARCH catalog_snapshots USING COVERING INDEX sqlite_autoindex_catalog_snapshots_1 (account_id=?) |
| `load_policy` | `SELECT id, revision, policy_json FROM policies` | **SCAN policies**<br>*Allowed:* republished to memory after a policy commit; one row per profile |
| `load_accounts` | `SELECT id, family, channel_json, label, plan, secret_ref, state, origin_machine, sync_scope, created_ms, updated_ms FROM accounts` | **SCAN accounts**<br>*Allowed:* configured accounts, loaded into memory |
| `migrate` | `SELECT count(*) FROM sqlite_schema` | **SCAN sqlite_master**<br>*Allowed:* migration backup decision |

#### `noli-gateway/src/ledger/usage_identity.rs`

| Site | Statement | Plan |
| --- | --- | --- |
| `identity` | `SELECT i.provider,i.email,COALESCE(a.label,i.label) FROM usage_account_identity i LEFT JOIN accounts a ON a.id=i.account_id WHERE i.account_id=?1` | SEARCH i USING INDEX sqlite_autoindex_usage_account_identity_1 (account_id=?)<br>SEARCH a USING INDEX sqlite_autoindex_accounts_1 (id=?) LEFT-JOIN |
| `group` | `SELECT i.account_id,COALESCE(a.label,i.label),a.id IS NOT NULL FROM usage_account_identity i LEFT JOIN accounts a ON a.id=i.account_id WHERE i.provider=?1 AN...` | SEARCH i USING INDEX usage_account_identity_email (provider=? AND email=?)<br>SEARCH a USING INDEX sqlite_autoindex_accounts_1 (id=?) LEFT-JOIN |

#### `noli-gateway/src/policy/replicate.rs`

| Site | Statement | Plan |
| --- | --- | --- |
| `promote` | `SELECT h.profile,h.key FROM replica_policy_heads h JOIN replica_ops o ON o.author=h.author AND o.seq=h.seq WHERE o.group_id=?1 AND o.author=?2 ORDER BY h.pro...` | SEARCH h USING COVERING INDEX replica_policy_heads_op (author=?)<br>SEARCH o USING INDEX sqlite_autoindex_replica_ops_1 (author=? AND seq=?)<br>**USE TEMP B-TREE FOR ORDER BY**<br>*Allowed:* one author's policy heads (replica_policy_heads_op, 0030) |
| `promote` | `DELETE FROM replica_policy_heads WHERE profile=?1 AND key=?2 AND author=?3 AND seq IN (SELECT seq FROM replica_ops WHERE group_id=?4 AND author=?3)` | SEARCH replica_policy_heads USING COVERING INDEX replica_policy_heads_op (author=? AND seq=? AND profile=? AND key=?)<br>LIST SUBQUERY 1<br>SEARCH replica_ops USING INDEX sqlite_autoindex_replica_ops_1 (author=?) |
| `append` | `INSERT INTO replica_applied(domain,author,seq) VALUES (?1,?2,?3)` |  |
| `seed_default` | `SELECT EXISTS(SELECT 1 FROM replica_policy_heads WHERE key LIKE '/roles/%' AND (profile='fleet' OR profile=?1))` | SCAN CONSTANT ROW<br>SCALAR SUBQUERY 1<br>SEARCH replica_policy_heads USING PRIMARY KEY (profile=?) |
| `seed_default` | `INSERT INTO replica_applied(domain,author,seq) VALUES (?1,?2,?3)` |  |
| `seed_default` | `INSERT INTO routing_role_suggestions(role,author,seq) VALUES ('default',?1,?2)` |  |

#### `noli-gateway/src/policy/settings.rs`

| Site | Statement | Plan |
| --- | --- | --- |
| `local_edit` | `SELECT EXISTS(SELECT 1 FROM routing_machine_fields WHERE profile=?1 AND field=?2)` | SCAN CONSTANT ROW<br>SCALAR SUBQUERY 1<br>SEARCH routing_machine_fields USING COVERING INDEX sqlite_autoindex_routing_machine_fields_1 (profile=? AND field=?) |
| `snapshot_edit` | `SELECT policy_json FROM routing_policy_baseline WHERE singleton=1` | SEARCH routing_policy_baseline USING INTEGER PRIMARY KEY (rowid=?) |
| `snapshot_edit` | `SELECT DISTINCT profile,key FROM replica_policy_heads WHERE profile='fleet' OR profile=?1 ORDER BY (profile!='fleet'),key` | SEARCH replica_policy_heads USING PRIMARY KEY (profile=?)<br>**USE TEMP B-TREE FOR ORDER BY**<br>*Allowed:* policy keys of two profiles |
| `snapshot_edit` | `SELECT field,desired_json FROM routing_machine_fields WHERE profile=?1 ORDER BY field` | SEARCH routing_machine_fields USING INDEX sqlite_autoindex_routing_machine_fields_1 (profile=?) |
| `materialize` | `UPDATE policies SET policy_json=?1,revision=revision+1 WHERE policy_json!=?1 OR ?2` | **SCAN policies**<br>*Allowed:* one row per profile |

#### `noli-gateway/src/pricing/card.rs`

| Site | Statement | Plan |
| --- | --- | --- |
| `list` | `SELECT DISTINCT model_ref FROM price_versions WHERE (?1 IS NULL OR model_ref=?1) ORDER BY model_ref` | **SCAN price_versions USING COVERING INDEX price_versions_lookup**<br>*Allowed:* price list view; one entry per priced model version |
| `list` | `SELECT c.id,c.card_json,v.effective_from_ms FROM price_versions v JOIN price_cards c ON c.id=v.card_id WHERE v.model_ref=?1 AND v.source='user' AND v.effecti...` | SEARCH v USING INDEX sqlite_autoindex_price_versions_1 (model_ref=? AND source=? AND effective_from_ms>?)<br>SEARCH c USING INDEX sqlite_autoindex_price_cards_1 (id=?) |
| `at` | `SELECT c.id,c.card_json,v.effective_from_ms FROM price_versions v JOIN price_cards c ON c.id=v.card_id WHERE v.model_ref=?1 AND v.effective_from_ms<=?2 ORDER...` | SEARCH v USING INDEX price_versions_lookup (model_ref=? AND effective_from_ms<?)<br>SEARCH c USING INDEX sqlite_autoindex_price_cards_1 (id=?)<br>**USE TEMP B-TREE FOR ORDER BY**<br>*Allowed:* one model's price versions |
| `insert` | `INSERT OR IGNORE INTO price_cards(id,model_ref,card_json,source) VALUES (?1,?2,?3,?4)` |  |
| `insert` | `INSERT INTO price_versions(model_ref,card_id,effective_from_ms,source,created_ms) VALUES (?1,?2,?3,?4,?5)` |  |

#### `noli-gateway/src/pricing/feed.rs`

| Site | Statement | Plan |
| --- | --- | --- |
| `new` | `SELECT fetched_ms,body FROM pricing_feed WHERE singleton=1 AND url=?1` | SEARCH pricing_feed USING INTEGER PRIMARY KEY (rowid=?) |
| `fetch` | `SELECT etag,body,fetched_ms FROM pricing_feed WHERE singleton=1 AND url=?1` | SEARCH pricing_feed USING INTEGER PRIMARY KEY (rowid=?) |
| `fetch` | `UPDATE pricing_feed SET fetched_ms=?1 WHERE singleton=1 AND fetched_ms<=?2` | SEARCH pricing_feed USING INTEGER PRIMARY KEY (rowid=?) |
| `fetch` | `SELECT card_id FROM price_versions WHERE model_ref=?1 AND source='feed' ORDER BY effective_from_ms DESC LIMIT 1` | SEARCH price_versions USING INDEX sqlite_autoindex_price_versions_1 (model_ref=? AND source=?) |
| `fetch` | `INSERT INTO pricing_feed(singleton,url,etag,fetched_ms,body) VALUES (1,?1,?2,?3,?4) ON CONFLICT(singleton) DO UPDATE SET url=excluded.url,etag=excluded.etag,...` |  |
| `snapshot_connection` | `SELECT url,fetched_ms,body FROM pricing_feed WHERE singleton=1` | SEARCH pricing_feed USING INTEGER PRIMARY KEY (rowid=?) |
| `pin_native_defaults` | `SELECT a.family,s.models_json FROM catalog_snapshots s JOIN accounts a ON a.id=s.account_id` | **SCAN s**<br>SEARCH a USING INDEX sqlite_autoindex_accounts_1 (id=?)<br>*Allowed:* one catalog snapshot per account |
| `pin_native_defaults` | `SELECT card_id FROM price_versions WHERE model_ref=?1 AND source='feed' ORDER BY effective_from_ms DESC LIMIT 1` | SEARCH price_versions USING INDEX sqlite_autoindex_price_versions_1 (model_ref=? AND source=?) |

#### `noli-gateway/src/pricing/reprice.rs`

| Site | Statement | Plan |
| --- | --- | --- |
| `retain_card` | `INSERT OR IGNORE INTO price_cards(id,model_ref,card_json,source) VALUES (?1,?2,?3,?4)` |  |
| `fleet_price` | `INSERT INTO fleet_attempt_prices(origin,attempt_id,cost_micros,price_card_id,cost_partial) VALUES (?1,?2,?3,?4,?5) ON CONFLICT(origin,attempt_id) DO UPDATE S...` |  |
| `incoming` | `SELECT card_json FROM price_cards WHERE id=?1` | SEARCH price_cards USING INDEX sqlite_autoindex_price_cards_1 (id=?) |
| `checkpoint_record` | `SELECT card_json FROM price_cards WHERE id=?1` | SEARCH price_cards USING INDEX sqlite_autoindex_price_cards_1 (id=?) |

#### `noli-gateway/src/quota/reader.rs`

| Site | Statement | Plan |
| --- | --- | --- |
| `LOAD_WINDOWS` | `SELECT account_id,window,source,used_bp,resets_ms,limit_window_seconds,observed_ms FROM quota_observations` | **SCAN quota_observations**<br>*Allowed:* loaded once at open; current windows per account |
| `LOAD_CREDITS` | `SELECT account_id,credits_json,source,observed_ms FROM quota_credit_observations` | **SCAN quota_credit_observations**<br>*Allowed:* loaded once at open; current credits per account |
| `ACCOUNT_WINDOWS` | `SELECT window,source,used_bp,resets_ms,limit_window_seconds,observed_ms FROM quota_observations WHERE account_id=?1` | SEARCH quota_observations USING INDEX sqlite_autoindex_quota_observations_1 (account_id=?) |
| `ACCOUNT_CREDITS` | `SELECT credits_json,source,observed_ms FROM quota_credit_observations WHERE account_id=?1` | SEARCH quota_credit_observations USING INDEX sqlite_autoindex_quota_credit_observations_1 (account_id=?) |
| `LOAD_UNIFIED` | `SELECT account_id,state_json,observed_ms FROM quota_unified_observations` | **SCAN quota_unified_observations**<br>*Allowed:* loaded once at open; one current header-reported Claude state per configured account, cascading on deletion |
| `ACCOUNT_UNIFIED` | `SELECT state_json,observed_ms FROM quota_unified_observations WHERE account_id=?1` | SEARCH quota_unified_observations USING INDEX sqlite_autoindex_quota_unified_observations_1 (account_id=?) |
| `load_cache` | `SELECT account_id,evidence_json,observed_ms,all_before_ms,paid_before_ms FROM quota_recovery` | **SCAN quota_recovery**<br>*Allowed:* loaded once at open; one current committed recovery record per configured account, cascading on deletion |
| `load_account` | `SELECT evidence_json,observed_ms,all_before_ms,paid_before_ms FROM quota_recovery WHERE account_id=?1` | SEARCH quota_recovery USING INDEX sqlite_autoindex_quota_recovery_1 (account_id=?) |
| `observe_recovery` | `SELECT EXISTS(SELECT 1 FROM routing_cooldowns WHERE account_id=?1 AND model='' AND until_ms>?2 AND json_extract(class_json,'$.failure.class')='quota_exhauste...` | SCAN CONSTANT ROW<br>SCALAR SUBQUERY 1<br>SEARCH routing_cooldowns USING INDEX sqlite_autoindex_routing_cooldowns_1 (account_id=? AND model=?) |
| `observe_recovery` | `INSERT INTO quota_recovery(account_id,evidence_json,observed_ms,all_before_ms,paid_before_ms) VALUES (?1,?2,?3,?4,?5) ON CONFLICT(account_id) DO UPDATE SET e...` |  |
| `observe_probe_permitted` | `INSERT INTO quota_model_window_absence(account_id,observed_ms) VALUES (?1,?2) ON CONFLICT(account_id) DO UPDATE SET observed_ms=excluded.observed_ms WHERE ex...` |  |
| `observe_probe_permitted` | `SELECT observed_ms FROM quota_model_window_absence WHERE account_id=?1` | SEARCH quota_model_window_absence USING INDEX sqlite_autoindex_quota_model_window_absence_1 (account_id=?) |
| `observe_probe_permitted` | `INSERT INTO quota_window_absence(account_id,window,observed_ms) VALUES (?1,?2,?3) ON CONFLICT(account_id,window) DO UPDATE SET observed_ms=excluded.observed_...` |  |
| `observe_probe_permitted` | `DELETE FROM quota_observations WHERE account_id=?1 AND window=?2 AND source=?3 AND observed_ms<=?4` | SEARCH quota_observations USING INDEX sqlite_autoindex_quota_observations_1 (account_id=? AND window=? AND source=?) |
| `observe_probe_permitted` | `DELETE FROM quota_observation_history WHERE account_id=?1 AND window=?2 AND observed_ms<=?3` | SEARCH quota_observation_history USING COVERING INDEX quota_history_read (account_id=? AND window=? AND observed_ms<?) |
| `observe_probe_permitted` | `SELECT EXISTS(SELECT 1 FROM quota_window_absence WHERE account_id=?1 AND window=?2 AND observed_ms>=?3)` | SCAN CONSTANT ROW<br>SCALAR SUBQUERY 1<br>SEARCH quota_window_absence USING INDEX sqlite_autoindex_quota_window_absence_1 (account_id=? AND window=?) |
| `observe_probe_permitted` | `SELECT limit_window_seconds FROM quota_observations WHERE account_id=?1 AND window=?2 AND resets_ms BETWEEN ?3-?5 AND ?3+?5 AND observed_ms<=?4 AND limit_win...` | SEARCH quota_observations USING INDEX sqlite_autoindex_quota_observations_1 (account_id=? AND window=?)<br>**USE TEMP B-TREE FOR ORDER BY**<br>*Allowed:* one account window's current observations |
| `observe_probe_permitted` | `INSERT INTO quota_observations(account_id,window,used_bp,resets_ms,limit_window_seconds,observed_ms,source) VALUES (?1,?2,?3,?4,?5,?6,?7) ON CONFLICT(account...` |  |
| `observe_probe_permitted` | `INSERT INTO quota_observation_history(account_id,window,used_bp,resets_ms,limit_window_seconds,observed_ms,source) VALUES (?1,?2,?3,?4,?5,?6,?7) ON CONFLICT(...` |  |
| `observe_probe_permitted` | `DELETE FROM quota_observation_history WHERE account_id=?1 AND window=?2 AND (observed_ms < (SELECT MAX(observed_ms)-?3 FROM quota_observation_history WHERE a...` | SEARCH quota_observation_history USING COVERING INDEX quota_history_read (account_id=? AND window=?)<br>SCALAR SUBQUERY 1<br>SEARCH quota_observation_history USING COVERING INDEX quota_history_read (account_id=? AND window=?)<br>LIST SUBQUERY 2<br>SEARCH quota_observation_history USING COVERING INDEX sqlite_autoindex_quota_observation_history_1 (account_id=? AND window=?)<br>CREATE BLOOM FILTER |
| `observe_probe_permitted` | `INSERT INTO quota_credit_observations(account_id,credits_json,observed_ms,source) VALUES (?1,?2,?3,?4) ON CONFLICT(account_id) DO UPDATE SET credits_json=exc...` |  |
| `observe_probe_permitted` | `INSERT INTO quota_unified_observations(account_id,state_json,observed_ms) VALUES (?1,?2,?3) ON CONFLICT(account_id) DO UPDATE SET state_json=excluded.state_j...` |  |
| `read_windows` | `SELECT used_bp,resets_ms,limit_window_seconds,observed_ms FROM quota_observation_history WHERE account_id=?1 AND window=?2 AND observed_ms<=?3 AND observed_m...` | SEARCH quota_observation_history USING INDEX sqlite_autoindex_quota_observation_history_1 (account_id=? AND window=? AND observed_ms>? AND observed_ms<?) |

#### `noli-gateway/src/replica/compaction.rs`

| Site | Statement | Plan |
| --- | --- | --- |
| `set_capability` | `INSERT INTO replica_compaction_peers(peer,supported) VALUES (?1,?2) ON CONFLICT(peer) DO UPDATE SET supported=excluded.supported WHERE supported<>excluded.su...` |  |
| `capable` | `SELECT supported FROM replica_compaction_peers WHERE peer=?1` | SEARCH replica_compaction_peers USING PRIMARY KEY (peer=?) |
| `base` | `SELECT through_seq FROM replica_usage_bases WHERE author=?1 AND group_id=?2` | SEARCH replica_usage_bases USING PRIMARY KEY (author=?) |
| `checkpoint` | `SELECT author,group_id,through_seq,payload_json,signature FROM replica_usage_checkpoints WHERE author=?1` | SEARCH replica_usage_checkpoints USING PRIMARY KEY (author=?) |
| `store` | `INSERT INTO replica_usage_checkpoints(author,group_id,through_seq,payload_json,signature,received_ms) VALUES (?1,?2,?3,?4,?5,?6) ON CONFLICT(author) DO UPDAT...` |  |
| `checkpoint_frontier` | `SELECT author,through_seq FROM replica_usage_checkpoints WHERE group_id=?1` | **SCAN replica_usage_checkpoints**<br>*Allowed:* one checkpoint per fleet author |
| `acknowledgement_needed` | `SELECT through_seq FROM replica_checkpoint_frontier WHERE peer=?1 AND author=?2` | SEARCH replica_checkpoint_frontier USING PRIMARY KEY (peer=? AND author=?) |
| `acknowledge` | `INSERT INTO replica_checkpoint_frontier(peer,author,through_seq) VALUES (?1,?2,?3) ON CONFLICT(peer,author) DO UPDATE SET through_seq=excluded.through_seq WH...` |  |
| `outgoing` | `SELECT author FROM replica_usage_checkpoints WHERE group_id=?1 ORDER BY author` | **SCAN replica_usage_checkpoints**<br>*Allowed:* one checkpoint per fleet author |
| `receive` | `SELECT local_machine FROM usage_projection_meta WHERE singleton=1` | SEARCH usage_projection_meta USING INTEGER PRIMARY KEY (rowid=?) |
| `receive` | `INSERT INTO replica_heads(domain,author,max_seq) VALUES ('gateway.usage',?1,?2) ON CONFLICT(domain,author) DO UPDATE SET max_seq=MAX(max_seq,excluded.max_seq)` |  |
| `receive` | `INSERT INTO replica_usage_bases(author,group_id,through_seq,received_ms) VALUES (?1,?2,?3,?4)` |  |
| `receive` | `UPDATE usage_projection_meta SET revision=revision+1 WHERE singleton=1` | SEARCH usage_projection_meta USING INTEGER PRIMARY KEY (rowid=?) |
| `merge_callers` | `SELECT thread_id FROM usage_caller_requests WHERE request_id=?1` | SEARCH usage_caller_requests USING INDEX sqlite_autoindex_usage_caller_requests_1 (request_id=?) |
| `merge_callers` | `INSERT INTO usage_caller_requests(request_id,thread_id,origin,local_ledger,created_ms,totals_json) VALUES (?1,?2,?3,0,?4,?5) ON CONFLICT(request_id) DO UPDAT...` |  |
| `restore_callers` | `SELECT c.author FROM replica_usage_checkpoints c JOIN replica_usage_bases b ON b.author=c.author AND b.group_id=c.group_id ORDER BY c.author` | **SCAN c**<br>SEARCH b USING PRIMARY KEY (author=?)<br>*Allowed:* one checkpoint per fleet author |
| `emit` | `SELECT author,seq,group_id,domain,key,payload_json,context_json,signature FROM replica_ops WHERE domain='gateway.usage' AND author=?1 AND group_id=?2 AND seq...` | SEARCH replica_ops USING INDEX replica_ops_domain (domain=? AND author=? AND seq>?) |
| `emit` | `SELECT EXISTS(SELECT 1 FROM fleet_requests WHERE origin=?1 AND request_id=?2 AND compacted=1) AND NOT EXISTS(SELECT 1 FROM requests WHERE id=?2) AND NOT EXIS...` | SCAN CONSTANT ROW<br>SCALAR SUBQUERY 1<br>SEARCH fleet_requests USING PRIMARY KEY (origin=? AND request_id=?)<br>SCALAR SUBQUERY 2<br>SEARCH requests USING COVERING INDEX sqlite_autoindex_requests_1 (id=?)<br>SCALAR SUBQUERY 3<br>SEARCH usage_request_outbox USING PRIMARY KEY (request_id=?) |
| `prune` | `SELECT author FROM replica_usage_checkpoints WHERE group_id=?1` | **SCAN replica_usage_checkpoints**<br>*Allowed:* one checkpoint per fleet author |
| `prune` | `SELECT max_seq FROM replica_frontier WHERE peer=?1 AND domain='gateway.usage' AND author=?2` | SEARCH replica_frontier USING PRIMARY KEY (peer=? AND domain=? AND author=?) |
| `prune` | `SELECT through_seq FROM replica_checkpoint_frontier WHERE peer=?1 AND author=?2` | SEARCH replica_checkpoint_frontier USING PRIMARY KEY (peer=? AND author=?) |
| `prune` | `SELECT EXISTS(SELECT 1 FROM fleet_attempts WHERE op_author=?1 AND op_seq<=?2) OR EXISTS(SELECT 1 FROM fleet_requests WHERE op_author=?1 AND op_seq<=?2) OR EX...` | SCAN CONSTANT ROW<br>SCALAR SUBQUERY 1<br>SEARCH fleet_attempts USING COVERING INDEX fleet_attempts_op (op_author=? AND op_seq<?)<br>SCALAR SUBQUERY 2<br>SEARCH fleet_requests USING COVERING INDEX fleet_requests_op (op_author=? AND op_seq<?)<br>SCALAR SUBQUERY 3<br>SEARCH replica_pending USING PRIMARY KEY (domain=? AND author=? AND seq<?) |
| `prune` | `SELECT COALESCE(MAX(received_ms),?3) FROM replica_ops WHERE domain='gateway.usage' AND author=?1 AND seq<=?2` | SEARCH replica_ops USING INDEX replica_ops_domain (domain=? AND author=? AND seq<?) |
| `prune` | `INSERT INTO replica_usage_bases(author,group_id,through_seq,received_ms) VALUES (?1,?2,?3,?4) ON CONFLICT(author) DO UPDATE SET group_id=excluded.group_id,th...` |  |
| `prune` | `DELETE FROM replica_applied WHERE domain='gateway.usage' AND author=?1 AND seq<=?2` | SEARCH replica_applied USING PRIMARY KEY (domain=? AND author=? AND seq<?) |
| `prune` | `DELETE FROM replica_ops WHERE domain='gateway.usage' AND author=?1 AND group_id=?2 AND seq<=?3` | SEARCH replica_ops USING INDEX replica_ops_domain (domain=? AND author=? AND seq<?)<br>SEARCH replica_usage_projects USING COVERING INDEX replica_usage_projects_op (origin=? AND seq=?)<br>SEARCH fleet_requests USING INDEX fleet_requests_op (op_author=? AND op_seq=?)<br>SEARCH fleet_attempts USING INDEX fleet_attempts_op (op_author=? AND op_seq=?)<br>SEARCH replica_policy_heads USING COVERING INDEX replica_policy_heads_op (author=? AND seq=?)<br>SEARCH replica_applied USING COVERING INDEX replica_applied_op (author=? AND seq=?) |

#### `noli-gateway/src/replica/domains.rs`

| Site | Statement | Plan |
| --- | --- | --- |
| `defaults_missing` | `SELECT COUNT(*) FROM replica_domain_grants WHERE peer=?1 AND domain IN ('gateway.policy','gateway.usage','gateway.secrets')` | SEARCH replica_domain_grants USING PRIMARY KEY (peer=? AND domain=?) |
| `offer_defaults` | `INSERT OR IGNORE INTO replica_domain_grants(peer,domain,granted_ms,revoked_ms) VALUES (?1,?2,?3,NULL)` |  |
| `set_grant` | `INSERT INTO replica_domain_grants(peer,domain,granted_ms,revoked_ms) VALUES (?1,?2,?3,?4) ON CONFLICT(peer,domain) DO UPDATE SET granted_ms=CASE WHEN ?4 IS N...` |  |
| `has_grant` | `SELECT revoked_ms IS NULL FROM replica_domain_grants WHERE peer=?1 AND domain=?2` | SEARCH replica_domain_grants USING PRIMARY KEY (peer=? AND domain=?) |

#### `noli-gateway/src/replica/exchange.rs`

| Site | Statement | Plan |
| --- | --- | --- |
| `page` | `SELECT rowid FROM replica_ops INDEXED BY replica_ops_domain WHERE domain=?1 AND author=?2 AND seq>?3 AND group_id=?4 ORDER BY seq LIMIT ?5` | SEARCH replica_ops USING INDEX replica_ops_domain (domain=? AND author=? AND seq>?) |
| `page` | `SELECT author,seq,group_id,domain,key,payload_json,context_json,signature FROM replica_ops WHERE rowid=?1` | SEARCH replica_ops USING INTEGER PRIMARY KEY (rowid=?) |

#### `noli-gateway/src/replica/journal.rs`

| Site | Statement | Plan |
| --- | --- | --- |
| `operation` | `SELECT author,seq,group_id,domain,key,payload_json,context_json,signature FROM replica_ops WHERE author=?1 AND seq=?2` | SEARCH replica_ops USING INDEX sqlite_autoindex_replica_ops_1 (author=? AND seq=?) |
| `frontier` | `SELECT author,max_seq FROM replica_heads WHERE domain=?1` | SEARCH replica_heads USING PRIMARY KEY (domain=?) |
| `append_context` | `SELECT o.author,o.seq,o.context_json FROM replica_ops o JOIN (SELECT author,MAX(seq) seq FROM replica_applied WHERE domain=?1 GROUP BY author) a ON a.author=...` | CO-ROUTINE a<br>SEARCH replica_applied USING PRIMARY KEY (domain=?)<br>SEARCH o USING INDEX replica_ops_domain (domain=?)<br>SEARCH a USING AUTOMATIC COVERING INDEX (author=?) |
| `append_context` | `SELECT context_json FROM replica_ops WHERE author=?1 AND seq=?2` | SEARCH replica_ops USING INDEX sqlite_autoindex_replica_ops_1 (author=? AND seq=?) |
| `signing_paused` | `WITH members(peer) AS (SELECT value FROM json_each(?1) m WHERE NOT EXISTS(SELECT 1 FROM replica_domain_grants g WHERE g.peer=m.value) OR EXISTS(SELECT 1 FROM...` | SCAN CONSTANT ROW<br>SCALAR SUBQUERY 4<br>SEARCH replica_heads USING COVERING INDEX replica_heads_author (author=?)<br>SCALAR SUBQUERY 5<br>SCAN m VIRTUAL TABLE INDEX 1:<br>CORRELATED SCALAR SUBQUERY 1<br>SEARCH g USING PRIMARY KEY (peer=?)<br>CORRELATED SCALAR SUBQUERY 2<br>SEARCH g USING PRIMARY KEY (peer=?)<br>SCALAR SUBQUERY 6<br>SCAN m VIRTUAL TABLE INDEX 1:<br>CORRELATED SCALAR SUBQUERY 1<br>SEARCH g USING PRIMARY KEY (peer=?)<br>CORRELATED SCALAR SUBQUERY 2<br>SEARCH g USING PRIMARY KEY (peer=?)<br>SEARCH d USING PRIMARY KEY (peer=?)<br>SCALAR SUBQUERY 7<br>SCAN m VIRTUAL TABLE INDEX 1:<br>CORRELATED SCALAR SUBQUERY 1<br>SEARCH g USING PRIMARY KEY (peer=?)<br>CORRELATED SCALAR SUBQUERY 2<br>SEARCH g USING PRIMARY KEY (peer=?)<br>SEARCH f USING PRIMARY KEY (peer=?)<br>SCALAR SUBQUERY 9<br>SCAN m VIRTUAL TABLE INDEX 1:<br>CORRELATED SCALAR SUBQUERY 1<br>SEARCH g USING PRIMARY KEY (peer=?)<br>CORRELATED SCALAR SUBQUERY 2<br>SEARCH g USING PRIMARY KEY (peer=?)<br>SEARCH f USING PRIMARY KEY (peer=?)<br>CORRELATED SCALAR SUBQUERY 8<br>SEARCH h USING PRIMARY KEY (domain=? AND author=?)<br>SEARCH d USING PRIMARY KEY (peer=? AND domain=?) |
| `append_in_transaction` | `SELECT COALESCE(MAX(max_seq),0) FROM replica_heads WHERE author=?1` | SEARCH replica_heads USING COVERING INDEX replica_heads_author (author=?) |
| `insert` | `SELECT payload_json FROM replica_ops WHERE domain='gateway.usage' AND author=?1 AND key=?2 LIMIT 1` | SEARCH replica_ops USING INDEX replica_ops_usage_identity (author=? AND key=?) |
| `insert` | `INSERT INTO replica_ops(author,seq,group_id,domain,key,payload_json,context_json,signature,received_ms) VALUES (?1,?2,?3,?4,?5,?6,?7,?8,?9)` | SEARCH replica_usage_projects USING COVERING INDEX replica_usage_projects_op (origin=? AND seq=?)<br>SEARCH fleet_requests USING INDEX fleet_requests_op (op_author=? AND op_seq=?)<br>SEARCH fleet_attempts USING INDEX fleet_attempts_op (op_author=? AND op_seq=?)<br>SEARCH replica_policy_heads USING COVERING INDEX replica_policy_heads_op (author=? AND seq=?)<br>SEARCH replica_applied USING COVERING INDEX replica_applied_op (author=? AND seq=?) |
| `receive` | `INSERT OR IGNORE INTO replica_rejected(peer,domain,author,seq,received_ms) VALUES (?1,?2,?3,?4,?5)` |  |
| `receive` | `INSERT INTO replica_peer_domains(peer,domain,authors_json) VALUES (?1,?2,?3) ON CONFLICT(peer,domain) DO UPDATE SET authors_json=excluded.authors_json WHERE ...` |  |
| `receive` | `DELETE FROM replica_frontier WHERE peer=?1 AND domain=?2 AND author NOT IN (SELECT value FROM json_each(?3))` | SEARCH replica_frontier USING PRIMARY KEY (peer=? AND domain=?)<br>LIST SUBQUERY 1<br>SCAN json_each VIRTUAL TABLE INDEX 1:<br>CREATE BLOOM FILTER |
| `receive` | `INSERT INTO replica_frontier(peer,domain,author,max_seq) VALUES (?1,?2,?3,?4) ON CONFLICT(peer,domain,author) DO UPDATE SET max_seq=excluded.max_seq WHERE ex...` |  |
| `receive` | `DELETE FROM replica_peer_domains WHERE peer=?1 AND domain NOT IN (SELECT value FROM json_each(?2))` | SEARCH replica_peer_domains USING PRIMARY KEY (peer=?)<br>LIST SUBQUERY 1<br>SCAN json_each VIRTUAL TABLE INDEX 1:<br>CREATE BLOOM FILTER |
| `validate_context` | `SELECT context_json FROM replica_ops WHERE author=?1 AND seq=?2` | SEARCH replica_ops USING INDEX sqlite_autoindex_replica_ops_1 (author=? AND seq=?) |
| `prior` | `SELECT MAX(COALESCE((SELECT MAX(seq) FROM replica_ops WHERE domain=?1 AND author=?2 AND group_id=?3),0),COALESCE((SELECT through_seq FROM replica_usage_bases...` | SCAN CONSTANT ROW<br>SCALAR SUBQUERY 1<br>SEARCH replica_ops USING INDEX replica_ops_domain (domain=? AND author=?)<br>SCALAR SUBQUERY 2<br>SEARCH replica_usage_bases USING PRIMARY KEY (author=?) |
| `apply_in_transaction` | `SELECT EXISTS(SELECT 1 FROM replica_applied WHERE domain=?1 AND author=?2 AND seq=?3)` | SCAN CONSTANT ROW<br>SCALAR SUBQUERY 1<br>SEARCH replica_applied USING PRIMARY KEY (domain=? AND author=? AND seq=?) |
| `apply_in_transaction` | `INSERT INTO replica_applied(domain,author,seq) VALUES (?1,?2,?3)` |  |
| `project_builtin` | `DELETE FROM replica_policy_heads WHERE profile=?1 AND key=?2 AND author=?3 AND seq=?4` | SEARCH replica_policy_heads USING COVERING INDEX replica_policy_heads_op (author=? AND seq=? AND profile=? AND key=?) |
| `project_builtin` | `INSERT INTO replica_policy_heads(profile,key,author,seq) VALUES (?1,?2,?3,?4)` |  |
| `pending` | `SELECT author,seq FROM replica_pending WHERE domain=?1 ORDER BY op_rowid LIMIT ?2` | SEARCH replica_pending USING COVERING INDEX replica_pending_order (domain=?) |
| `ready_after` | `SELECT p.author,p.seq FROM replica_pending p JOIN replica_ops o ON o.rowid=p.op_rowid WHERE p.domain=?1 AND o.group_id=?2 AND p.author IN (SELECT value FROM ...` | SEARCH p USING COVERING INDEX replica_pending_order (domain=?)<br>LIST SUBQUERY 1<br>SCAN json_each VIRTUAL TABLE INDEX 1:<br>CREATE BLOOM FILTER<br>SCALAR SUBQUERY 2<br>SEARCH replica_ops USING COVERING INDEX sqlite_autoindex_replica_ops_1 (author=? AND seq=?)<br>SEARCH o USING INTEGER PRIMARY KEY (rowid=?) |
| `candidates` | `SELECT o.author,o.seq,o.group_id,o.domain,o.key,o.payload_json,o.context_json,o.signature FROM replica_ops o JOIN replica_policy_heads h ON h.author=o.author...` | SEARCH h USING PRIMARY KEY (profile=? AND key=?)<br>SEARCH o USING INDEX sqlite_autoindex_replica_ops_1 (author=? AND seq=?)<br>**USE TEMP B-TREE FOR ORDER BY**<br>*Allowed:* the competing heads of one policy key |
| `policy_conflicts` | `SELECT profile,key FROM replica_policy_heads GROUP BY profile,key HAVING COUNT(*)>1 ORDER BY profile,key` | **SCAN replica_policy_heads**<br>*Allowed:* policy heads: one per profile and key |
| `peer_frontier` | `SELECT EXISTS(SELECT 1 FROM replica_peer_domains WHERE peer=?1 AND domain=?2)` | SCAN CONSTANT ROW<br>SCALAR SUBQUERY 1<br>SEARCH replica_peer_domains USING PRIMARY KEY (peer=? AND domain=?) |
| `peer_frontier` | `SELECT author,max_seq FROM replica_frontier WHERE peer=?1 AND domain=?2` | SEARCH replica_frontier USING PRIMARY KEY (peer=? AND domain=?) |
| `peer_authors` | `SELECT authors_json FROM replica_peer_domains WHERE peer=?1 AND domain=?2` | SEARCH replica_peer_domains USING PRIMARY KEY (peer=? AND domain=?) |

#### `noli-gateway/src/replica/projects.rs`

| Site | Statement | Plan |
| --- | --- | --- |
| `current` | `SELECT p.seq,o.group_id,o.payload_json FROM replica_usage_projects p JOIN replica_ops o ON o.author=p.origin AND o.seq=p.seq WHERE p.origin=?1 AND p.project_...` | SEARCH p USING PRIMARY KEY (origin=? AND project_id=?)<br>SEARCH o USING INDEX sqlite_autoindex_replica_ops_1 (author=? AND seq=?) |
| `project` | `UPDATE replica_usage_projects SET seq=?3 WHERE origin=?1 AND project_id=?2 AND seq<?3` | SEARCH replica_usage_projects USING PRIMARY KEY (origin=? AND project_id=?) |
| `project` | `INSERT INTO replica_usage_projects(origin,project_id,seq) VALUES (?1,?2,?3)` |  |
| `bump_usage_revision` | `UPDATE usage_projection_meta SET revision=revision+1 WHERE singleton=1` | SEARCH usage_projection_meta USING INTEGER PRIMARY KEY (rowid=?) |
| `publish` | `INSERT INTO replica_applied(domain,author,seq) VALUES (?1,?2,?3)` |  |
| `lookup` | `SELECT o.payload_json FROM replica_usage_projects p JOIN replica_ops o ON o.author=p.origin AND o.seq=p.seq WHERE p.origin=?1 AND p.project_id=?2` | SEARCH p USING PRIMARY KEY (origin=? AND project_id=?)<br>SEARCH o USING INDEX sqlite_autoindex_replica_ops_1 (author=? AND seq=?) |

#### `noli-gateway/src/replica/serve.rs`

| Site | Statement | Plan |
| --- | --- | --- |
| `offers` | `SELECT o.payload_json FROM replica_ops o JOIN replica_applied a ON a.domain=o.domain AND a.author=o.author AND a.seq=o.seq WHERE o.domain=?1 AND o.author=?2 ...` | SEARCH o USING INDEX replica_ops_domain (domain=? AND author=?)<br>SEARCH a USING COVERING INDEX replica_applied_op (author=? AND seq=? AND domain=?) |
| `own` | `SELECT payload_json FROM replica_ops WHERE domain=?1 AND author=?2 AND group_id=?3 ORDER BY seq DESC LIMIT 1` | SEARCH replica_ops USING INDEX replica_ops_domain (domain=? AND author=?) |

#### `noli-gateway/src/replica/usage.rs`

| Site | Statement | Plan |
| --- | --- | --- |
| `apply` | `SELECT EXISTS(SELECT 1 FROM fleet_requests WHERE origin=?1 AND request_id=?2 AND compacted=1)` | SCAN CONSTANT ROW<br>SCALAR SUBQUERY 1<br>SEARCH fleet_requests USING PRIMARY KEY (origin=? AND request_id=?) |
| `apply` | `SELECT payload_json FROM fleet_attempt_records WHERE origin=?1 AND attempt_id=?2` | SEARCH a USING PRIMARY KEY (origin=? AND attempt_id=?)<br>SEARCH o USING INDEX sqlite_autoindex_replica_ops_1 (author=? AND seq=?) LEFT-JOIN |
| `apply` | `INSERT OR IGNORE INTO fleet_attempts(origin,attempt_id,op_author,op_seq,usage_created_ms,usage_thread,usage_caller,usage_request_id,usage_response_id,usage_c...` | SEARCH fleet_attempt_prices USING PRIMARY KEY (origin=? AND attempt_id=?) |
| `apply` | `INSERT INTO fleet_requests(origin,request_id,seq,op_author,op_seq,usage_created_ms,usage_thread,usage_caller,usage_finished_ms,usage_attempts,usage_component...` |  |
| `apply` | `UPDATE usage_projection_meta SET revision=revision+1 WHERE singleton=1` | SEARCH usage_projection_meta USING INTEGER PRIMARY KEY (rowid=?) |
| `snapshot` | `SELECT r.id,r.origin_machine,r.project_id,r.fleet_project_id,r.thread_id,r.task_id,r.component,r.created_ms,a.n,a.account_id,COALESCE(ac.label,'Removed accou...` | SEARCH a USING INDEX sqlite_autoindex_attempts_1 (id=?)<br>SEARCH r USING INDEX sqlite_autoindex_requests_1 (id=?)<br>SEARCH ac USING INDEX sqlite_autoindex_accounts_1 (id=?) LEFT-JOIN |
| `enqueue` | `INSERT INTO usage_outbox(attempt_id,payload_json) VALUES (?1,?2) ON CONFLICT(attempt_id) DO UPDATE SET payload_json=COALESCE(usage_outbox.payload_json,exclud...` |  |
| `request_snapshot` | `SELECT created_ms,finished_ms,origin_machine,caller_kind,project_id,fleet_project_id,thread_id,task_id,component,COALESCE(resolved_model,requested_model),sta...` | SEARCH requests USING INDEX sqlite_autoindex_requests_1 (id=?) |
| `request_snapshot` | `SELECT COUNT(*) FROM attempts WHERE request_id=?1` | SEARCH attempts USING COVERING INDEX sqlite_autoindex_attempts_2 (request_id=?) |
| `enqueue_request` | `INSERT INTO usage_request_outbox(request_id,payload_json) VALUES (?1,?2) ON CONFLICT(request_id) DO UPDATE SET payload_json=excluded.payload_json` |  |
| `snapshot_request` | `SELECT o.attempt_id FROM usage_outbox o JOIN attempts a ON a.id=o.attempt_id WHERE a.request_id=?1 AND o.payload_json IS NULL` | SEARCH a USING INDEX sqlite_autoindex_attempts_2 (request_id=?)<br>SEARCH o USING PRIMARY KEY (attempt_id=?) |
| `snapshot_request` | `SELECT EXISTS(SELECT 1 FROM usage_request_outbox WHERE request_id=?1 AND payload_json IS NULL)` | SCAN CONSTANT ROW<br>SCALAR SUBQUERY 1<br>SEARCH usage_request_outbox USING PRIMARY KEY (request_id=?) |
| `publish_pending` | `SELECT attempt_id,payload_json FROM usage_outbox ORDER BY attempt_id LIMIT ?1` | **SCAN usage_outbox**<br>*Allowed:* the unpublished outbox, drained in key order |
| `publish_pending` | `DELETE FROM usage_outbox WHERE attempt_id=?1` | SEARCH usage_outbox USING PRIMARY KEY (attempt_id=?) |
| `publish_pending` | `SELECT request_id,payload_json FROM usage_request_outbox ORDER BY request_id LIMIT ?1` | **SCAN usage_request_outbox**<br>*Allowed:* the unpublished outbox, drained in key order |
| `publish_pending` | `DELETE FROM usage_request_outbox WHERE request_id=?1` | SEARCH usage_request_outbox USING PRIMARY KEY (request_id=?) |
| `freshness` | `SELECT author,MAX(received_ms) FROM (SELECT author,received_ms FROM replica_usage_frontier UNION ALL SELECT author,received_ms FROM replica_usage_bases) WHER...` | CO-ROUTINE (subquery-2)<br>COMPOUND QUERY<br>LEFT-MOST SUBQUERY<br>**SCAN replica_usage_frontier**<br>UNION ALL<br>**SCAN replica_usage_bases**<br>SCAN (subquery-2)<br>**USE TEMP B-TREE FOR GROUP BY**<br>*Allowed:* usage freshness (#286): one row per fleet author |
| `fleet_sql` | `SELECT origin,payload_json FROM fleet_priced_attempt_records AS fleet_attempts WHERE 1=1` | **SCAN a USING INDEX fleet_attempts_op**<br>SEARCH o USING INDEX sqlite_autoindex_replica_ops_1 (author=? AND seq=?) LEFT-JOIN<br>SEARCH p USING PRIMARY KEY (origin=? AND attempt_id=?) LEFT-JOIN<br>*Allowed:* prefix completed with indexed filters (#286, #289 priced view) |
| `fleet_sql` | `SELECT origin,request_id,payload_json FROM fleet_request_records AS fleet_requests WHERE compacted=0` | **SCAN r USING INDEX fleet_requests_finished**<br>SEARCH o USING INDEX sqlite_autoindex_replica_ops_1 (author=? AND seq=?) LEFT-JOIN<br>*Allowed:* prefix completed with indexed filters (#286) |

#### `noli-gateway/src/router/cooldown.rs`

| Site | Statement | Plan |
| --- | --- | --- |
| `load` | `SELECT account_id,model,until_ms,failures,class_json FROM routing_cooldowns` | **SCAN routing_cooldowns**<br>*Allowed:* loaded once into memory; at most two independent scopes per cooling account and model |
| `save_ordered` | `SELECT MAX(all_before_ms,paid_before_ms) FROM quota_recovery WHERE account_id=?1` | SEARCH quota_recovery USING INDEX sqlite_autoindex_quota_recovery_1 (account_id=?) |
| `save_ordered` | `INSERT INTO routing_cooldowns(account_id,model,scope,until_ms,failures,class_json) VALUES (?1,?2,?3,?4,?5,?6) ON CONFLICT(account_id,model,scope) DO UPDATE S...` |  |
| `clear_ordered` | `DELETE FROM routing_cooldowns WHERE account_id=?1 AND model=?2 AND scope=?3` | SEARCH routing_cooldowns USING INDEX sqlite_autoindex_routing_cooldowns_1 (account_id=? AND model=? AND scope=?) |
| `retire_quota` | `DELETE FROM routing_cooldowns WHERE account_id=?1 AND model='' AND json_extract(class_json,'$.failure.class')='quota_exhausted' AND json_extract(class_json,'...` | SEARCH routing_cooldowns USING INDEX sqlite_autoindex_routing_cooldowns_1 (account_id=? AND model=?) |

#### `noli-gateway/src/secrets_sync/mod.rs`

| Site | Statement | Plan |
| --- | --- | --- |
| `set_local_grant` | `SELECT json_extract(payload_json,'$.granted') FROM replica_ops WHERE domain=?1 AND author=?2 AND group_id=?3 AND key=?4 ORDER BY seq DESC LIMIT 1` | SEARCH replica_ops USING INDEX replica_ops_domain (domain=? AND author=?) |
| `recipients` | `SELECT author,public_key FROM secret_sync_keys WHERE group_id=?1` | SEARCH secret_sync_keys USING INDEX sqlite_autoindex_secret_sync_keys_1 (group_id=?) |
| `leases` | `SELECT lease_json FROM secret_sync_leases WHERE group_id=?1` | SEARCH secret_sync_leases USING INDEX sqlite_autoindex_secret_sync_leases_1 (group_id=?) |
| `lease_releases` | `SELECT account_id,epoch,released_to,released_ms FROM secret_sync_lease_releases WHERE group_id=?1` | SEARCH secret_sync_lease_releases USING INDEX sqlite_autoindex_secret_sync_lease_releases_1 (group_id=?) |
| `release_lease` | `INSERT INTO secret_sync_lease_releases(group_id,account_id,epoch,released_to,released_ms) VALUES (?1,?2,?3,?4,?5) ON CONFLICT(group_id,account_id) DO UPDATE ...` |  |
| `clear_lease_release` | `DELETE FROM secret_sync_lease_releases WHERE group_id=?1 AND account_id=?2` | SEARCH secret_sync_lease_releases USING INDEX sqlite_autoindex_secret_sync_lease_releases_1 (group_id=? AND account_id=?) |
| `head` | `SELECT envelope_json FROM secret_sync_heads WHERE group_id=?1 AND account_id=?2` | SEARCH secret_sync_heads USING INDEX sqlite_autoindex_secret_sync_heads_1 (group_id=? AND account_id=?) |
| `withdrawals` | `SELECT account_id,epoch,sequence,retain_local,author,seq,installed FROM secret_sync_withdrawals WHERE group_id=?1` | SEARCH secret_sync_withdrawals USING INDEX sqlite_autoindex_secret_sync_withdrawals_1 (group_id=?) |
| `withdrawal` | `SELECT epoch,sequence,retain_local,author,seq,installed FROM secret_sync_withdrawals WHERE group_id=?1 AND account_id=?2` | SEARCH secret_sync_withdrawals USING INDEX sqlite_autoindex_secret_sync_withdrawals_1 (group_id=? AND account_id=?) |
| `head_id` | `SELECT author,seq FROM secret_sync_heads WHERE group_id=?1 AND account_id=?2` | SEARCH secret_sync_heads USING INDEX sqlite_autoindex_secret_sync_heads_1 (group_id=? AND account_id=?) |
| `mark_installed` | `INSERT INTO secret_sync_installed(group_id,account_id,author,seq) VALUES (?1,?2,?3,?4) ON CONFLICT(group_id,account_id) DO UPDATE SET author=excluded.author,...` |  |
| `applied` | `SELECT EXISTS(SELECT 1 FROM replica_applied WHERE domain=?1 AND author=?2 AND seq=?3)` | SCAN CONSTANT ROW<br>SCALAR SUBQUERY 1<br>SEARCH replica_applied USING PRIMARY KEY (domain=? AND author=? AND seq=?) |
| `require_dependencies` | `SELECT EXISTS(SELECT 1 FROM replica_pending pending JOIN replica_ops predecessor ON predecessor.rowid=pending.op_rowid WHERE predecessor.group_id=?1 AND pend...` | SCAN CONSTANT ROW<br>SCALAR SUBQUERY 1<br>SEARCH pending USING PRIMARY KEY (domain=? AND author=? AND seq<?)<br>SEARCH predecessor USING INTEGER PRIMARY KEY (rowid=?) |
| `reenabled` | `SELECT author,seq FROM secret_sync_reenabled WHERE group_id=?1 AND account_id=?2 AND withdrawal_author=?3 AND withdrawal_seq=?4` | SEARCH secret_sync_reenabled USING INDEX sqlite_autoindex_secret_sync_reenabled_1 (group_id=? AND account_id=?) |
| `apply` | `INSERT INTO secret_sync_keys(group_id,author,public_key) VALUES (?1,?2,?3) ON CONFLICT(group_id,author) DO UPDATE SET public_key=excluded.public_key` |  |
| `apply` | `SELECT lease_json FROM secret_sync_leases WHERE group_id=?1 AND account_id=?2` | SEARCH secret_sync_leases USING INDEX sqlite_autoindex_secret_sync_leases_1 (group_id=? AND account_id=?) |
| `apply` | `INSERT INTO secret_sync_leases(group_id,account_id,lease_json) VALUES (?1,?2,?3) ON CONFLICT(group_id,account_id) DO UPDATE SET lease_json=excluded.lease_json` |  |
| `apply` | `INSERT INTO secret_sync_heads(group_id,account_id,author,seq,envelope_json,installed) VALUES (?1,?2,?3,?4,?5,0) ON CONFLICT(group_id,account_id) DO UPDATE SE...` |  |
| `apply` | `UPDATE secret_sync_withdrawals SET installed=1 WHERE group_id=?1 AND account_id=?2` | SEARCH secret_sync_withdrawals USING INDEX sqlite_autoindex_secret_sync_withdrawals_1 (group_id=? AND account_id=?) |
| `apply` | `INSERT INTO secret_sync_withdrawals(group_id,account_id,epoch,sequence,retain_local,author,seq,installed) VALUES (?1,?2,?3,?4,?5,?6,?7,0) ON CONFLICT(group_i...` |  |
| `apply` | `DELETE FROM secret_sync_reenabled WHERE group_id=?1 AND account_id=?2` | SEARCH secret_sync_reenabled USING INDEX sqlite_autoindex_secret_sync_reenabled_1 (group_id=? AND account_id=?) |
| `apply` | `DELETE FROM secret_sync_heads WHERE group_id=?1 AND account_id=?2` | SEARCH secret_sync_heads USING INDEX sqlite_autoindex_secret_sync_heads_1 (group_id=? AND account_id=?) |
| `apply` | `DELETE FROM secret_sync_status WHERE group_id=?1 AND account_id=?2` | SEARCH secret_sync_status USING INDEX sqlite_autoindex_secret_sync_status_1 (group_id=? AND account_id=?) |
| `apply` | `INSERT INTO secret_sync_reenabled(group_id,account_id,withdrawal_author,withdrawal_seq,author,seq) VALUES (?1,?2,?3,?4,?5,?6) ON CONFLICT(group_id,account_id...` |  |
| `apply` | `SELECT epoch,holder,sequence FROM secret_sync_status WHERE group_id=?1 AND account_id=?2` | SEARCH secret_sync_status USING INDEX sqlite_autoindex_secret_sync_status_1 (group_id=? AND account_id=?) |
| `apply` | `INSERT INTO secret_sync_status(group_id,account_id,epoch,holder,sequence,needs_sign_in,op_author,op_seq) VALUES (?1,?2,?3,?4,?5,1,?6,?7) ON CONFLICT(group_id...` |  |
| `apply` | `INSERT INTO secret_sync_grants(group_id,subject,author,seq,granted,handled) VALUES (?1,?2,?3,?4,?5,0) ON CONFLICT(group_id,subject,author) DO UPDATE SET seq=...` |  |
| `revocations` | `SELECT subject,author,seq FROM secret_sync_grants WHERE group_id=?1 AND granted=0 AND (?2=0 OR handled=0)` | SEARCH secret_sync_grants USING INDEX sqlite_autoindex_secret_sync_grants_1 (group_id=?) |

#### `noli-server/src/gateway/accounting.rs`

| Site | Statement | Plan |
| --- | --- | --- |
| `forecast_transition` | `SELECT window,observed_ms FROM quota_observations WHERE account_id=?1 ORDER BY observed_ms,source` | SEARCH quota_observations USING INDEX sqlite_autoindex_quota_observations_1 (account_id=?)<br>**USE TEMP B-TREE FOR ORDER BY**<br>*Allowed:* one account's current windows |
| `forecast_transition` | `SELECT MIN(observed_ms) FROM (SELECT observed_ms FROM quota_observation_history WHERE account_id=?1 AND window=?2 AND observed_ms<=?3 AND observed_ms>=?4 ORD...` | CO-ROUTINE (subquery-1)<br>SEARCH quota_observation_history USING COVERING INDEX sqlite_autoindex_quota_observation_history_1 (account_id=? AND window=? AND observed_ms>? AND observed_ms<?)<br>SEARCH (subquery-1) |

#### `noli-server/src/gateway/auth_store.rs`

| Site | Statement | Plan |
| --- | --- | --- |
| `put_rule` | `INSERT INTO routing_machine_fields(profile,field,desired_json) VALUES (?1,?2,?3) ON CONFLICT(profile,field) DO UPDATE SET desired_json=excluded.desired_json` |  |

#### `noli-server/src/gateway/executor.rs`

| Site | Statement | Plan |
| --- | --- | --- |
| `finalized_cost` | `SELECT cost_micros FROM attempts WHERE id=?1 AND status!='open'` | SEARCH attempts USING INDEX sqlite_autoindex_attempts_1 (id=?) |

#### `noli-server/src/gateway/replica.rs`

| Site | Statement | Plan |
| --- | --- | --- |
| `membership_revision` | `SELECT grants FROM replica_input_revision WHERE singleton=1` | SEARCH replica_input_revision USING INTEGER PRIMARY KEY (rowid=?) |
| `startup_secret_withdrawals` | `SELECT EXISTS(SELECT 1 FROM secret_sync_installed WHERE group_id=?1 AND account_id=?2 AND author=?3 AND seq=?4)` | SCAN CONSTANT ROW<br>SCALAR SUBQUERY 1<br>SEARCH secret_sync_installed USING INDEX sqlite_autoindex_secret_sync_installed_1 (group_id=? AND account_id=?) |
| `prepare_membership` | `SELECT grants FROM replica_input_revision WHERE singleton=1` | SEARCH replica_input_revision USING INTEGER PRIMARY KEY (rowid=?) |
| `checkpoint_exchange` | `SELECT author,through_seq FROM replica_checkpoint_frontier WHERE peer=?1` | SEARCH replica_checkpoint_frontier USING PRIMARY KEY (peer=?) |
| `publish_usage` | `SELECT outbox FROM replica_input_revision WHERE singleton=1` | SEARCH replica_input_revision USING INTEGER PRIMARY KEY (rowid=?) |

#### `noli-server/src/gateway/rpc_policy.rs`

| Site | Statement | Plan |
| --- | --- | --- |
| `view` | `SELECT s.role FROM routing_role_suggestions s JOIN replica_policy_heads h ON h.author=s.author AND h.seq=s.seq WHERE h.profile='fleet'` | **SCAN s**<br>SEARCH h USING COVERING INDEX replica_policy_heads_op (author=? AND seq=? AND profile=?)<br>*Allowed:* role suggestions (a handful) |
| `snapshot` | `SELECT id,revision FROM policies` | **SCAN policies**<br>*Allowed:* one row per profile |
| `handle_set` | `SELECT revision FROM policies` | **SCAN policies**<br>*Allowed:* one row per profile |
| `handle_set` | `INSERT INTO routing_machine_fields(profile,field,desired_json) VALUES (?1,?2,?3) ON CONFLICT(profile,field) DO UPDATE SET desired_json=excluded.desired_json` |  |

#### `noli-server/src/gateway/rpc_usage.rs`

| Site | Statement | Plan |
| --- | --- | --- |
| `read` | `SELECT machine_id,name FROM usage_machine_names` | **SCAN usage_machine_names**<br>*Allowed:* usage read (#286): one name per machine |
| `read` | `INSERT INTO usage_machine_names(machine_id,name) VALUES (?1,?2) ON CONFLICT(machine_id) DO UPDATE SET name=excluded.name WHERE usage_machine_names.name<>excl...` |  |

#### `noli-server/src/gateway/secrets_sync.rs`

| Site | Statement | Plan |
| --- | --- | --- |
| `ready_recipients` | `SELECT EXISTS(SELECT 1 FROM secret_sync_keys WHERE group_id=?1 AND author=?2 AND public_key=?3)` | SCAN CONSTANT ROW<br>SCALAR SUBQUERY 1<br>SEARCH secret_sync_keys USING INDEX sqlite_autoindex_secret_sync_keys_1 (group_id=? AND author=?) |
| `pass` | `SELECT account_id FROM secret_sync_heads WHERE group_id=?1` | SEARCH secret_sync_heads USING COVERING INDEX sqlite_autoindex_secret_sync_heads_1 (group_id=?) |
| `pass` | `UPDATE secret_sync_grants SET handled=1 WHERE group_id=?1 AND author=?2 AND seq=?3` | SEARCH secret_sync_grants USING INDEX sqlite_autoindex_secret_sync_grants_1 (group_id=?) |
| `observe_withdrawals` | `SELECT EXISTS(SELECT 1 FROM secret_sync_installed WHERE group_id=?1 AND account_id=?2 AND author=?3 AND seq=?4)` | SCAN CONSTANT ROW<br>SCALAR SUBQUERY 1<br>SEARCH secret_sync_installed USING INDEX sqlite_autoindex_secret_sync_installed_1 (group_id=? AND account_id=?) |
| `install_withdrawal` | `SELECT EXISTS(SELECT 1 FROM replica_applied WHERE domain=?1 AND author=?2 AND seq=?3)` | SCAN CONSTANT ROW<br>SCALAR SUBQUERY 1<br>SEARCH replica_applied USING PRIMARY KEY (domain=? AND author=? AND seq=?) |
| `install_withdrawal` | `SELECT author,seq FROM secret_sync_installed WHERE group_id=?1 AND account_id=?2` | SEARCH secret_sync_installed USING INDEX sqlite_autoindex_secret_sync_installed_1 (group_id=? AND account_id=?) |
| `acknowledge_withdrawal` | `UPDATE secret_sync_withdrawals SET installed=1 WHERE group_id=?1 AND account_id=?2 AND author=?3 AND seq=?4` | SEARCH secret_sync_withdrawals USING INDEX sqlite_autoindex_secret_sync_withdrawals_1 (group_id=? AND account_id=?) |
| `install` | `SELECT installed FROM secret_sync_heads WHERE group_id=?1 AND account_id=?2` | SEARCH secret_sync_heads USING INDEX sqlite_autoindex_secret_sync_heads_1 (group_id=? AND account_id=?) |
| `install` | `UPDATE secret_sync_heads SET installed=0 WHERE group_id=?1 AND account_id=?2 AND installed=1` | SEARCH secret_sync_heads USING INDEX sqlite_autoindex_secret_sync_heads_1 (group_id=? AND account_id=?) |
| `install` | `UPDATE secret_sync_heads SET installed=1 WHERE group_id=?1 AND account_id=?2 AND envelope_json=?3` | SEARCH secret_sync_heads USING INDEX sqlite_autoindex_secret_sync_heads_1 (group_id=? AND account_id=?) |
| `publish` | `UPDATE secret_sync_heads SET installed=1 WHERE group_id=?1 AND account_id=?2` | SEARCH secret_sync_heads USING INDEX sqlite_autoindex_secret_sync_heads_1 (group_id=? AND account_id=?) |
| `head_operation` | `SELECT author,seq FROM secret_sync_heads WHERE group_id=?1 AND account_id=?2` | SEARCH secret_sync_heads USING INDEX sqlite_autoindex_secret_sync_heads_1 (group_id=? AND account_id=?) |
| `failed_status` | `SELECT epoch,holder,sequence,op_author,op_seq FROM secret_sync_status WHERE group_id=?1 AND account_id=?2` | SEARCH secret_sync_status USING INDEX sqlite_autoindex_secret_sync_status_1 (group_id=? AND account_id=?) |
| `install_forge` | `SELECT installed FROM secret_sync_heads WHERE group_id=?1 AND account_id=?2` | SEARCH secret_sync_heads USING INDEX sqlite_autoindex_secret_sync_heads_1 (group_id=? AND account_id=?) |
| `install_forge` | `UPDATE secret_sync_heads SET installed=1 WHERE group_id=?1 AND account_id=?2 AND envelope_json=?3` | SEARCH secret_sync_heads USING INDEX sqlite_autoindex_secret_sync_heads_1 (group_id=? AND account_id=?) |
| `install_forge_withdrawal` | `SELECT author,seq FROM secret_sync_installed WHERE group_id=?1 AND account_id=?2` | SEARCH secret_sync_installed USING INDEX sqlite_autoindex_secret_sync_installed_1 (group_id=? AND account_id=?) |
| `publish_forge` | `UPDATE secret_sync_heads SET installed=1 WHERE group_id=?1 AND account_id=?2` | SEARCH secret_sync_heads USING INDEX sqlite_autoindex_secret_sync_heads_1 (group_id=? AND account_id=?) |
| `native_fences` | `SELECT envelope_json FROM secret_sync_heads WHERE group_id=?1` | SEARCH secret_sync_heads USING INDEX sqlite_autoindex_secret_sync_heads_1 (group_id=?) |

#### `noli-server/src/gateway/telemetry.rs`

| Site | Statement | Plan |
| --- | --- | --- |
| `capability` | `SELECT EXISTS(SELECT 1 FROM gateway_telemetry_capabilities WHERE account_id=?1 AND peer=?2 AND binding=?3)` | SCAN CONSTANT ROW<br>SCALAR SUBQUERY 1<br>SEARCH gateway_telemetry_capabilities USING INDEX sqlite_autoindex_gateway_telemetry_capabilities_1 (account_id=? AND peer=?) |
| `record_capability` | `DELETE FROM gateway_telemetry_capabilities WHERE account_id=?1 AND binding<>?2` | SEARCH gateway_telemetry_capabilities USING INDEX sqlite_autoindex_gateway_telemetry_capabilities_1 (account_id=?) |
| `record_capability` | `INSERT INTO gateway_telemetry_capabilities(account_id,peer,binding) VALUES (?1,?2,?3) ON CONFLICT(account_id,peer) DO UPDATE SET binding=excluded.binding WHE...` |  |
| `row` | `SELECT owner,token,reserved_until_ms,next_probe_ms,result_json FROM gateway_telemetry WHERE group_id=?1 AND account_id=?2` | SEARCH gateway_telemetry USING INDEX sqlite_autoindex_gateway_telemetry_1 (group_id=? AND account_id=?) |
| `handle_action` | `INSERT INTO gateway_telemetry(group_id,account_id,electorate_json,owner,token,reserved_until_ms,next_probe_ms) VALUES (?1,?2,?3,?4,?5,?6,0) ON CONFLICT(group...` |  |
| `handle_action` | `UPDATE gateway_telemetry SET result_json=?3,next_probe_ms=MAX(next_probe_ms,?4),reserved_until_ms=0 WHERE group_id=?1 AND account_id=?2` | SEARCH gateway_telemetry USING INDEX sqlite_autoindex_gateway_telemetry_1 (group_id=? AND account_id=?) |
| `recheck` | `SELECT EXISTS(SELECT 1 FROM gateway_quota_rechecks WHERE group_id=?1 AND account_id=?2 AND owner=?3 AND token=?4)` | SCAN CONSTANT ROW<br>SCALAR SUBQUERY 1<br>SEARCH gateway_quota_rechecks USING INDEX sqlite_autoindex_gateway_quota_rechecks_1 (group_id=? AND account_id=?) |
| `grant_recheck` | `SELECT owner,token,until_ms FROM gateway_quota_rechecks WHERE group_id=?1 AND account_id=?2` | SEARCH gateway_quota_rechecks USING INDEX sqlite_autoindex_gateway_quota_rechecks_1 (group_id=? AND account_id=?) |
| `grant_recheck` | `INSERT INTO gateway_quota_rechecks(group_id,account_id,owner,token,until_ms) VALUES (?1,?2,?3,?4,?5) ON CONFLICT(group_id,account_id) DO UPDATE SET owner=exc...` |  |
| `release_recheck` | `DELETE FROM gateway_quota_rechecks WHERE group_id=?1 AND account_id=?2 AND owner=?3 AND token=?4` | SEARCH gateway_quota_rechecks USING INDEX sqlite_autoindex_gateway_quota_rechecks_1 (group_id=? AND account_id=?) |
| `expedite_rows` | `UPDATE gateway_telemetry SET next_probe_ms=MAX(?3,COALESCE(json_extract(result_json,'$.completed_ms'),0)+?4) WHERE group_id=?1 AND account_id=?2 AND next_pro...` | SEARCH gateway_telemetry USING INDEX sqlite_autoindex_gateway_telemetry_1 (group_id=? AND account_id=?) |
| `expedite_rows` | `SELECT next_probe_ms FROM gateway_telemetry WHERE group_id=?1 AND account_id=?2` | SEARCH gateway_telemetry USING INDEX sqlite_autoindex_gateway_telemetry_1 (group_id=? AND account_id=?) |
| `telemetry_admit` | `INSERT INTO gateway_telemetry(group_id,account_id,electorate_json,next_probe_ms,result_json) VALUES (?1,?2,'[]',?3,?4) ON CONFLICT(group_id,account_id) DO UP...` |  |
<!-- gateway-inventory:end -->
