# Issue snapshots

An issue remains external context during a task attempt. Native issue reads record immutable revisions of its title, body, labels, state, assignees and milestone. The thread shows escaped before/after values. Provider edits never rewrite a user prompt, replace instructions, rename the task thread or start another attempt.

Each revision combines the provider's `updated_at` timestamp with a SHA-256 content hash. Labels and assignees use canonical set ordering; exact text, null versus empty, milestone identity and assignee metadata remain significant. The timestamp alone cannot hide a same-timestamp edit. Revision zero is the immutable start snapshot and matches the saga's initial fetch provenance.

## Observation and lifecycle

A request captures its attempt sequence, authorization epoch, origin/trust revision and optional repository actor binding before native HTTP. A newer request fences older responses. The commit rechecks persisted account, origin and binding authority in the same SQLite transaction as the snapshot, lifecycle notice and thread event. An explicit account read has no default-binding dependency; a repository-bound read retains its exact binding generation. Stale timestamps, contradictory metadata, actor changes, revoked credentials and conflicting move aliases cannot publish private bytes.

Closing or reopening updates the same attempt. Reopening does not allocate another thread or worktree. GitHub transfers follow the verified global issue node. GitLab transfers require the source issue's native `moved_to_id` before locating the target. The target repository must separately admit the same acting account before Noli fetches its body. Current association metadata follows the provider move; original start provenance and instruction history do not change.

A scoped 404 means unavailable, not proof of deletion rather than a hidden private issue. A permission failure accepts no new issue content. Both retain the attempt and prior immutable snapshots. Historical model reads require current permission to the associated issue. Restoration records a lifecycle change without restarting work.

## Canonical saga integration

`task_snapshot_start_in` runs inside the real saga reservation transaction before filesystem effects. `task_snapshot_refresh_saga(project_id, attempt_id, cancel)` uses the stored project and owning machine during recovery, including before a thread exists. It does not fabricate a conversation or relax the public thread reader's Active-phase requirement.

Concurrent Resume and Continue calls reuse the reserved attempt, captured launch settings and seed. Recovery compares the attempt, project fields, launch configuration and native Fetch authority after slow reads. It does not treat the project's notification revision alone as a source change: discovering a Push binding during seed launch advances that revision without changing the Fetch source. Changed attempt records, project/source fields, launch configuration and native authorization still block stale recovery before publication or watcher installation.

Prethread observations remain in `task_snapshot_changes`. After actual thread publication the saga calls `Core::task_snapshot_publish_pending(attempt_id)`. The nullable `event_seq` publication receipt makes that call restart-safe and idempotent. Events that precede native session startup attach to the real binding when it activates. Projection rebuilding retains the same diffs.

`Runtime::task_snapshot_refresh` and `task_snapshot_read` derive the issue from the canonical association. A native host caller supplies the real owning thread; model arguments cannot choose another conversation. `Core::task_snapshot_notices` returns bounded, ordered typed notices with attempt/thread IDs, revision IDs and lifecycle classes only. Provider title, body, URLs and display names stay out of model wakes and dispatcher notices. Watcher185 owns admitted, coalesced delivery; read-tool187 owns the live native caller and scoped tool response.

Each change calls185's real `snapshot_notice_in` inside its commit transaction. A wake-ingress failure rolls back the revision and diff rather than dropping the agent notice. Watcher polling calls `task_snapshot_refresh_watched`, which reuses185's conditional read client and shared native GraphQL/REST budgets at Watcher priority. Browser and manual saga reads retain Interactive priority.

For retained native cursors, `task_snapshot_read_scoped` returns the immutable snapshot and an opaque `TaskSnapshotReadGuard`. `task_snapshot_capture_read_guard` admits ID-only attempt/watch lookup without copying issue content. Both capture the stored same-thread association and canonical177 `TaskAttempt.revision`, and retain174/183's existing `ForgeCacheLease`. `ensure_task_snapshot_read_guard` rechecks provider permission, the exact attempt revision, target association, account/binding/trust and availability before every continuation. Returning a moved issue to the same repository and native handle does not revive an old cursor. The guard never substitutes the thread's Git repository for the issue's target repository. Native187 retains its own real session/generation and cancellation fences.

The baseline schema stores immutable snapshots, immutable change content, current freshness/availability and request-result hashes. It references the canonical attempt model rather than duplicating it.

## Future regression and native scenarios

No checks run during feature implementation. The final integrated campaign should run:

- `cargo test -p noli-core task_snapshot` for exact six-field hashes, null/empty values, size bounds, same-timestamp changes, replay/CAS freshness, reconnect/origin/binding commit races, atomic wake ingress, prethread deletion/publication, restart/projection replay, both providers' transfer aliases and round-trip transfer generations.
- `cargo test -p noli-forge task_snapshot` for bounded native global lookup, explicit GitLab move evidence, wrong node/origin rejection, partial GraphQL rejection and permission/unavailable responses.
- `cd packages && bun test presentation/src/timeline/task-snapshots.test.ts` for exact text and metadata display rules.
- `cargo run -p noli-server --example task_snapshots_smoke` for a real OMP runtime, native TLS fixture providers, disposable Git task Start, exact retained user instructions, thread diffs, close/reopen, transfer, permission loss, unavailable/restored observations and restart projection.
- In real Chromium, load `app/test/task-snapshots-browser-oracle.ts` against the actual app, open the disposable native thread and navigate to its server-backed snapshot row. Use real keyboard input to open the disclosure, then call `assertSnapshotThread` for exact escaped values, retained instructions, visible keyboard focus and narrow-width stacking. This oracle mounts no fixture component and supplies no fake store.

The native example requires `NOLI_TEST_SNAPSHOTS_NATIVE_INPUT` to name a qualifier-owned disposable SDK/bridge/profile fixture. Its `.noli-disposable-native-fixture` must contain `noli-native-qualification-v1`. Only its `managed-omp` and `bridge-releases` trees are copied. Escaping and cyclic links are rejected. Use `NOLI_TEST_NATIVE_MODEL` for the campaign's explicit disposable model selection. Never use a user application directory, database, home credentials or `gh`/`glab` identity. Missing genuine native inputs fail rather than selecting a fake adapter.

The shared native provider exposes state8 for targetC, repository19, and state9 for the original targetB, repository18. Both repositories bind the same native account. GitLab moves use source `moved_to_id` metadata109 then99; GitHub retains global node `I_91`. Provider bodies exceed4096 bytes so native187 can request1024-byte pages, retain a real cursor, move B to C and back to B, and require the old continuation to fail without returning retained bytes.

The source scenarios do not establish native callback, Chromium, packaged macOS ARM64/Linux x86-64, fleet or milestone acceptance. Those require the final coherent stack, actual captured runtime/browser evidence and the parent's canonical milestone merge request.
