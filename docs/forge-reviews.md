# Native review authoring

Open a linked pull request or merge request with **Review** in the thread's session statistics. The adjacent link still opens the forge. Noli resolves the review through the thread's selected native repository and account; a same-number review in another repository is not substituted.

The review panel uses the existing application theme, system type, compact controls and escaped text. Its colors follow the active theme. The fallback palette is panel `#141617`, text `#ddc7a1`, secondary text `#ad9d81`, border `#32302f` and focus accent `#e78a4e`. Description, diff and discussion text never becomes HTML. Files use disclosure rows rather than another full-screen editor. Controls wrap at narrow widths, preserve keyboard focus indication and add no motion.

## Operations

| Operation | GitHub and Enterprise | GitLab and self-hosted | Outcome evidence |
| --- | --- | --- | --- |
| Initial creation |173 native CreateReview port |173 native CreateReview port |173 canonical journal reconciliation |
| Title, description and base | Pull request PATCH | Merge request PUT | Desired fields on the exact native review |
| Draft and ready | Convert/mark-ready GraphQL mutations | Explicit draft-title transition | Observed native draft state |
| Reviewers | Request named logins, additive provider semantics | Set numeric native reviewer IDs | Requested logins or exact reviewer ID set |
| Diff | Bounded native files pages | Bounded native diffs pages | Head/base/start/updated revision before and after read |
| Review threads | GraphQL review-thread pages and viewer permissions | Native discussions and author/project-role permissions | Typed child handles under the selected review |
| Reply | Reply to the exact GraphQL review thread | Add a note to the exact discussion | Exact body plus operation marker and acting author |
| Resolve/unresolve | ViewerCanResolve/ViewerCanUnresolve | Developer-or-higher or review author, resolvable note | Observed thread resolution state |
| Submit review | Approve, request changes or comment; commit pinned | Not presented as a GitHub review event | Exact actor, event, commit and operation marker |
| Approval | Not presented as a GitLab approval | Capability-gated approve/unapprove; approve carries SHA | Acting user's approval state on the unchanged head |

GitHub authors cannot approve or request changes on their own review. A comment is a distinct action. GitLab's approval capability is not aggregate approval-rule satisfaction or permission to merge.182 owns merge-readiness policy. Unknown or unavailable GitLab approval permission does not enable its button. Provider rejection never triggers a CLI fallback or another account.

GitLab Community Edition merge inspection reads the same protected branches, project merge settings, permissions, CI and discussion requirements as other GitLab deployments. A 404 from the Premium approval-state or external-status-check endpoint counts as not configured only when native `/metadata` explicitly reports `enterprise: false`. The same edition evidence permits an omitted merge-train setting to mean disabled. Existing endpoint responses are still captured and validated. Permission failures, unknown deployment editions, malformed settings and unreadable rules stay fail-closed. Enterprise Edition's missing feature endpoints remain unknown because a 404 alone cannot distinguish an unlicensed feature from hidden configuration.

When GitLab's complete native requirement set explicitly requires no pipeline and no external checks, the absence of a pipeline passes the CI precondition. Missing required pipelines and incomplete requirement evidence still block.

### Prompt native merge preparation

Once local proof and review are complete, an authorized agent calls the native
merge proposal directly. Noli captures current protection and CI evidence;
separate detail, discussion, lifecycle and CI reads are not prerequisites.
Lifecycle reads describe subscriptions and to-dos, not merge readiness. The
explicit integration target takes precedence over the repository default, and
landing there does not authorize downstream promotion or deployment.

GitLab preparation reuses project, review and current-pipeline evidence only
within one fenced observation. Protection and approvals bracket CI; a final
review/target read closes the observation. Final-send preparation repeats the
fences after transport admission. No cross-operation evidence cache, enlarged
quota, protection bypass or automatic mutation retry is introduced.

The local-provider regression allows at most 48 additional requests and five
seconds from proposal through dispatch, after five requests have already spent
the actor's budget. Those 48 include two concurrent background reads. It covers
both an explicitly optional pipeline and required successful CI. Human approval
and genuine provider backoff are outside this fast-path budget; production
transport deadlines and quotas are unchanged.

Closed, already-merged, draft, calculating and unknown reviews return distinct
`forge_merge_closed`, `forge_merge_already_merged`, `forge_merge_draft`,
`forge_merge_calculating` and `forge_merge_state_unknown` errors. Concurrent
manual merges therefore do not suggest reopening a review.

Slow native write calls show one replaceable, read-only composer notice after
two seconds. It distinguishes local authorization, preparation, human approval,
transport admission, final validation, send and outcome recording. Completion
or cancellation clears only that call's notice. Automatic approval creates no
approval prompt; decisions remain in the dock.

`noli_forge_status` includes the header-independent `local` rate window and, when
busy, bounded active/queued counts, reserve, backoff and mutation-slot pressure,
plus how many agent reads, writes and background (watch and refresh) reads the
current local window admitted. Agent reads and writes may spend the interactive
reserve; background reads cannot. A provider window counts a request's estimated
cost only until its reply reports the provider's own remaining value.
These are local scheduler observations, not measurements of provider HTTP or
bridge/IPC latency. Admission and validation deadlines are classified separately;
an admission deadline names each blocking budget with its reset.
Rate-limit retry hints carry the longest applicable known blocking timer; when
only occupied slots, in-flight replies or unknown timing prevent admission, no
numeric retry time is invented. A retry hint never authorizes replay of an
uncertain write.

Use a watch only for actual pending work. `ready` requires stable native CI
success, no unresolved review threads and no behind/conflicted branch; it does
not invent a Greptile or Macroscope requirement. `green` checks native CI only.
An explicitly empty required-check set can pass; configured requirements still
apply, and watch completion is not authorization to merge.

Title and description edits preserve GitLab draft state. Ready/draft is an explicit action. A closing reference is added only after checking **Close an issue when merged** and supplying a positive issue number. An associated task does not add `Closes #N` automatically.

## Native read details and CI content consent

`reviews/detail` returns `approvals` when provider evidence is available: GitLab's `approvals_required`, `approvals_left`, and native `approved_by` users; GitHub's native `review_decision`. Missing counts or decisions remain unknown, not approval or merge permission.

Exact-head CI reads resolve the selected review/ref to its commit and query that commit's pipelines/check suites. GitLab MR refs and GitHub pull refs need not equal a pipeline's recorded source-branch name. A supplied SHA must still match the current review head; account, repository, pipeline, job and attempt fences remain enforced.

GitLab issue list filters use native `opened`, `closed`, or `all` state, `asc`/`desc` sort, and native ordering keys including `iid`. Invalid filters identify the offending field and supported values; `open` is not silently translated to GitLab `opened`.

When a native agent requests an unpermitted job log, provider report or JUnit artifact, Noli records an exact-content consent question in the message dock. Questions are coalesced per current session and content selection and survive thread switches. The timeline is read-only. The prompt is capability-gated by `forge.read_consent@1`; older clients receive the standard unsupported-item placeholder rather than an undecodable input. A controller may permit that exact job/run/SHA/attempt/content class for five minutes, at most 256 KiB across 16 serialized pages, or deny it. Grants do not cross session/account changes or restart. Granting one content class never grants another. The agent retries its native read after the controller permits it; provider text cannot self-authorize access.

A thread whose approval mode is Yolo (resolved as for forge writes, including an inherited OMP `tools.approvalMode: yolo`) needs no dock question (#359). Noli records the grant itself for the same exact content, with the same lifetime, byte and page limits, and the read returns content on the first call. A controller's standing denial of that content still applies. These automatic grants last only while the thread stays in Yolo: after it switches to Always ask or Write, the next read of that content asks in the dock again, while grants a person gave are kept. `noli_forge_status` reports Yolo as `write_approval: "automatic"`.

Managed OMP does not receive Noli's stored forge credentials. Its sanitizer includes `GITLAB_TOKEN`: the synchronous managed CLI/worker host suppresses dotenv refill, then removes credential names before model code or tool execution starts. Native `glab` therefore receives no inert token overriding its own configured authentication. Model-free SDK helpers retain invalid-credential pins inside their separate isolated boundary. Other tool-service credentials from the user's own environment are not borrowed by native forge transport. Native forge account tokens stay in the account service's transport, not session configuration or tool arguments.

Managed OMP pins `XDG_CONFIG_HOME` to its private profile, which `gh` and `glab` would otherwise read before their own defaults. The launcher therefore sets `GH_CONFIG_DIR` and `GLAB_CONFIG_DIR` to the directories those CLIs used before that pin, so the user's existing logins stay visible to agent tools and their child shells. For `gh` that is `$XDG_CONFIG_HOME/gh` from the server's or launch environment, otherwise `%AppData%\GitHub CLI` on Windows, otherwise `~/.config/gh`. For `glab` it is the legacy `~/.config/glab-cli` when that holds a `config.yml`, otherwise `glab-cli` under `$XDG_CONFIG_HOME` or the platform default (`~/.config` on Linux, `~/Library/Application Support` on macOS, `%LOCALAPPDATA%` on Windows). A `GH_CONFIG_DIR` or `GLAB_CONFIG_DIR` the user already set passes through unchanged. Only directory paths are passed; tokens stay in each CLI's own storage.

## Authority and recovery

Every write is `ForgeMutationPayload::Review { action }` with `ForgeMutationPrecondition::Review { head_sha, base_sha, updated_at }`. The target and any child thread are typed handles carrying origin, account and stable repository identity. Provider URLs are display destinations, not authorization inputs.

Timestamp preconditions compare parsed instants at full provider precision. `2026-10-17T11:25:30.590Z`, `2026-10-17T11:25:30.590+00:00` and `2026-10-17T07:25:30.590-04:00` match. A different instant, including a sub-millisecond change, still conflicts. This also applies to pinned diff/discussion reads, issue and comment edits, board edits and decomposition approval. Invalid timestamps never match.

The renderer calls the real authenticated `forge.approvals` Prepare route.172 derives the subject, actor, owner and durable command identity, validates the provider operation, and publishes an exact pending approval to the existing InputDock.181 does not decide or dispatch a write itself. All181 actions use per-operation approval, including replies. They cannot consume a low-impact comment grant. The approval shows the acting account, deployment, target and exact fields. Native producer access remains main-only; no model-provided role can turn an advisor into a writer.

The shared172 dispatcher prepares again after transport admission and compares the actual native write fingerprint before consuming approval and claiming the journal operation.181 repeats provider permissions and the pinned revision during that preparation. GitHub review submission supplies `commit_id`; GitLab approval supplies `sha`, so a GitLab approve binds the displayed head and base only, and unrelated merge request activity (notes, labels) does not conflict. Other provider endpoints do not offer an atomic compare-and-set for the whole review revision. Their last native observation is checked before send, and a changed or ambiguous later observation cannot silently acknowledge a different revision.

A lost reply or restart reconciles by reads only. Appends require their exact operation marker, content and provider author. Changed markers, duplicates, moved heads and incomplete scans are not success. State-changing operations reconcile against the exact target's observed desired state; they do not claim an event-level provider receipt where the provider exposes none. Absence never permits replay. **Check outcome** in Forge activity performs reconciliation, not another write.

Native `noli_forge_write_status_v1` reads remain bound to the original binding, native session, process generation and proposing agent. A relaunch, replacement session or different agent does not inherit that read authority merely because the account is signed in or approval mode is automatic. An owner mismatch returns `forge_write_status_owner_required`, not an approval-decision error. An authenticated authorized user can use **Check outcome** to inspect the retained operation without proposing or replaying it.

Cancellation before the durable send claim records a definite no-send failure against the exact prepared record, even though cancellation has ended the caller's send authority. That compare-and-set cannot overwrite a concurrent send claim or completed outcome. Legacy operations already left `prepared` remain inspectable through **Check outcome**: `prepared` means no durable send claim exists, not that reconciliation will resume the write. Repeated inspection preserves their identity and revision and never sends the operation.

Reads use canonical native account/cache services. An explicit offline read uses174's local cache lease without provider HTTP or token refresh. Cached data is marked stale and cannot enable writes. Online collection reads fence owner and actor before cache adoption. Switching thread, account, machine or revision invalidates the selected observation.

The page limits are 50 files/threads per page and 20 pages. A GitHub thread contains at most 100 comments in one observation, with an explicit truncation indicator. Binary, missing and oversized patches remain visibly unavailable. Reconciliation that cannot finish within these bounds stays unknown. No additional PR watcher or timer is installed; 17 and 185 retain actionable watch ownership.

## Review lifecycle and comment tools

The native `reviews` read tool also accepts `discover` queries. List, status and exact source-branch lookup are repository-scoped and paginated. Status scopes are authored, assigned and review-requested. GitLab uses the native reviewer assignment for review-requested status. GitHub returns CI rollup and review decision with the page. GitLab status uses one bounded batch for pipeline and merge status, never a request per review. Source-branch lookup carries the stable source repository identity, so equal branch names in forks cannot select another review.

Review writes retain the existing `kind: review` approval path. `action: lifecycle` wraps a typed change for close/reopen, discussion lock/unlock, source-branch update, subscription, labels, assignees, milestone and merge options. GitLab also supports merge-request deletion and native to-dos. GitHub updates the branch with its expected head; GitLab requests a rebase. GitHub revert creates a revert pull request through GraphQL. GitLab reverts the merge commit to an explicitly selected branch whose current SHA must match the displayed target SHA. Provider-specific operations reject the other forge rather than guessing a substitute.

Read `lifecycle` with the review handle (`{op: "lifecycle", handle}`) to inspect the acting account's subscription and selected merge request's pending to-do IDs. Completing a GitLab to-do requires one of those exact IDs. Other requests' to-dos cannot be completed through this review handle.

`action: comment` supports top-level comments, inline comments, owned comment edits/deletions and native pending feedback. GitHub drafts belong to a pending review; GitLab drafts are native draft notes. Read `comments` with the review handle (`{op: "comments", handle, read}`) to obtain published comments, pending reviews or draft notes. Like `threads`, it takes no revision: only `files` binds the displayed head and base. Edit, delete and publish carry the exact observed reference, including body, last-update identity where available and position. GitHub positions retain commit, path, side and line range. GitLab positions retain base/start/head SHAs, both paths and old/new line identities. These writes do not replace reply or resolve on existing review threads.

Comment and lifecycle revisions compare parsed timestamp instants, including sub-millisecond precision. Equivalent offset or fractional spellings do not invalidate an observation. A genuinely different instant still conflicts, as do changed SHAs, body, position, native identity or author. An absent comment timestamp matches only another absent timestamp.

GitLab bulk draft publishing takes the exact observed draft set, not a wildcard. The acting user must own every edited, deleted or published comment or draft. New comments and drafts carry the operation marker. Reconciliation checks marker, content, author and position without sending again. A missing deleted resource is not proof of this operation, since another client or a permission change can hide it. Such deletion recovery stays unknown. Branch updates, rebases and commit reverts also stay unknown when provider reads cannot attribute the changed commit to the exact operation. Never repeat an unknown write to force a success label.

Approval fields show these exact identities in the message dock. Deleting a merge request, comment or draft uses the existing destructive-confirmation approval tier. Timeline rows name the lifecycle or comment change and remain read-only. No lifecycle watcher or polling loop is added.

## Source and qualification

The implementation is in `crates/noli-ui-api/src/forge_reviews.rs`, `crates/noli-forge/src/reviews.rs`, `crates/noli-forge/src/reviews/writes.rs`, `crates/noli-server/src/forge_reviews.rs`, and the `ForgeReview`/`ForgeResourceDetails` renderer. Localized registration, journal evidence and operation-history changes use the existing modules. Approval persistence is part of the baseline schema.

`crates/noli-forge/tests/native_reviews.rs` prepares stateful disposable-provider regressions through the real native HTTP transport. It covers every provider action, lost responses, transport recreation with the same serialized identity, unchanged effect counts across reconciliation, stale heads, parent-thread mismatch, permission refusal, a push during diff fetch, changed/truncated markers and self-review restrictions. These fixtures are not live-provider or durable-runtime restart evidence.

`app/src/lib/forge-reviews.test.ts` covers exact payload/precondition construction, explicit-only closing references, native reviewer identifiers, revision changes and preservation of untrusted strings. `app/scripts/review-authoring-scenario.ts` drives the real mounted app and authenticated native bridge. It does not fabricate IPC, provider replies or approval inputs.

The scheduled qualifier supplies a manifest inside its isolated temporary data root. It contains `appUrl`, `bridgeUrl`, `isolationRoot`, `machineId`, `threadId`, the exact accessible `reviewButtonName`, `provider`, `disposableProviderRepository`, `expectedActor`, and `cases`. Each case contains a canonical `ForgeReviewAction`, `decision` and `expectedState`. The native qualifier must open the correct thread and link its disposable review before starting the browser. The script rejects non-loopback app/bridge URLs, records actual operation IDs and evidence, and captures approval screenshots at390px with reduced motion. Use the actual qualification package's Playwright dependency. Do not run against the user's data directory or account repositories.

The current directive defers every check and review to final integrated verification. After complete source integration and the combined 172 DTO/schema checkpoint, the final qualifier runs:

- `cargo test -p noli-forge --test native_reviews`
- `bun test src/lib/forge-reviews.test.ts` from `app`
- The repository's schema/type generation and Svelte checks, once for the combined source.
- `bun app/scripts/review-authoring-scenario.ts --manifest <isolated-native-manifest>` for GitHub and self-hosted GitLab.

### Actual provider and UI acceptance scenarios

1. Use two explicitly provisioned disposable native accounts on each deployment.173 creates a review without a closing reference. Select it in Noli and confirm the provider's title, branches, draft, actor, diff and threads.
2. Exercise every operation in the table. For each action, capture the immutable journal payload, approval digest, visible actor, one accepted decision and native provider observation. Deny another copy and prove no upstream effect. Check GitHub reviewer addition and GitLab reviewer replacement separately.
3. Push another head after displaying the diff and while an approval waits for transport admission. The old approval must not send against the new revision. Refresh, inspect the new diff and prepare a different approval explicitly.
4. In the disposable native network fixture, drop the acknowledgment after each committed action. Restart the actual server with the same isolated database. Reconcile and prove the provider effect count remains one. Also drop before commit, edit/remove a marker and truncate a scan; the operation remains unknown without replay.
5. Exercise a GitHub self-approval, a GitLab deployment with no approval capability, a denied reviewer account, a nonresolvable discussion, and a thread handle from another review. Confirm refusal before an unauthorized effect. Test an actual advisor-host write attempt through172's producer; forged role or account fields must not mint authority.
6. Revoke or switch the actor while a read and a queued approval are in flight. No stale response or grant may cross the captured context. Stop provider reachability and open an already cached review offline; prove zero provider/refresh requests and disabled write controls.
7. Put HTML, script-like text, long paths, bidi controls and link-shaped strings in provider content. At narrow and desktop widths, inspect escaped content, keyboard submission, focus and unchanged account/target approval. Verify reply, resolve, unresolve, deny and stale-refresh paths in real Chromium, then in the packaged app.
8. Verify17 actionable watch semantics still wake only for actionable changes through185.181 must not create a second watch or include provider bodies in trusted wake instructions.

Issue #254 qualification ran on October 17, 2026. In a fresh isolated Linux clone on `build-host`, `native_review_comments` passed 9 tests, `native_review_lifecycle` passed 11, `native_reviews` passed 8, discovery passed 8, and the durable mutation suite passed 13. `cargo check -p noli-server` passed. UI, client, mobile-client, agent and wire schemas were regenerated through their Rust contract tests. The isolated clone was removed after qualification.

Locally, package TypeScript checking passed and the review presentation/approval/change suites passed 37 tests. App checks passed with zero errors and 38 warnings in unchanged components. These fixture and contract checks do not claim live-provider, browser-interaction or packaged-app qualification of the acceptance scenarios above. No merge request was opened for #254.

After rebasing #254 onto the approved #248 timestamp-instant fix, the follow-up native suites passed 11 comment tests, 12 lifecycle tests and 9 existing review tests. Both forges accept equivalent offsets and reject one-nanosecond stale instants for the new reads and writes. Draft ownership and exact-set GitLab publication retain their body, position and author fences. This follow-up also ran in a uniquely named fresh `build-host` clone, which was deleted afterward.

## Agent labels, milestones and boards

`noli_forge_write_v1` accepts `payload.kind: "board"`. Use `mutation.action: "project_field"` for a GitHub Projects item field or `"move"` for a GitLab issue board list transition. Copy the exact item handle and `updated_at` from `noli_forge_read_v1` with `resource: "boards"`, and supply `precondition: {"kind":"updated_at","value":"<observed revision>"}`. The field definition, expected value, and source and destination lists come from that same native board observation.

These operations use the existing journal and dock approval queue. They recheck native permissions, field options, list scopes and item revision before dispatch. The timeline only records the change and outcome. GitHub field edits preserve other fields. GitLab moves use the native list transition and preserve unrelated labels and assignees. Cross-kind moves retain the source scope as GitLab does. Unsupported subscription-tier lists are not fabricated.

`native_boards` exercises the agent JSON proposal, typed resolution, shared mutation dispatcher and native TLS transport for both providers. Provider fixtures cover all supported field types, list kinds, denied access, stale observations and final-send denial. They do not prove packaged-app or live-provider qualification.

### Label and milestone lifecycle

`noli_forge_read_v1` with `resource: "metadata"` lists or gets typed labels, milestones and GitLab iterations. `request.read.action` is `labels`, `label`, `milestones`, `milestone`, `iterations` or `iteration`. Lists use native one-based `page` values, at most 50 items per page and 20 pages, with `next_page` and `truncated` in the result. `scope: {"scope":"repository"}` selects the current repository. GitLab also accepts `{"scope":"gitlab_group","group_id":"<native ID>"}`, restricted to the project's namespace and its observed parent chain. `include_inherited` never includes descendants or unrelated groups. Automatically scheduled iterations may have null titles and descriptions. GitHub iteration fields remain part of Projects reads.

Use `payload.kind: "metadata"`, the selected repository handle as `target`, and `precondition: {"kind":"metadata"}` for writes. `mutation.action` supports `create_label`, `edit_label`, `delete_label`, `clone_label`, `create_milestone`, `edit_milestone` and `delete_milestone`. Edits carry the exact `expected` snapshot from a native read. Deletes also require `confirmed: true` and are destructive approvals. Preparation checks account authority, current permissions, native identity and the complete expected fields before returning one native request. Create operations require a complete bounded absence check. Issue milestone assignment by number or title is unchanged.

Label fields are `name`, `color`, `description` and nullable `priority`. GitHub accepts hexadecimal colors; GitLab also accepts CSS named colors, normalized to hexadecimal for comparison. Priority belongs only to GitLab project labels. Milestone fields are `title`, `description`, nullable `due_date`, nullable `start_date` and `closed`. GitLab dates use `YYYY-MM-DD`; GitHub due dates also accept RFC3339 timestamps and do not support start dates. A GitLab milestone is created active, then closed with a separately approved edit. Editing can reopen it or clear either date.

Resolve a clone source with `clone_repository` and `path: "owner/repository"` or a GitLab namespace/project path. It returns the native `ForgeRepository`, including its stable ID. Use that typed `source_repository` with `clone_sources` for a paginated label list or `clone_source` for one name on the same deployment and account. Each `clone_label` approves one source snapshot, destination scope and name. The destination must be absent unless `expected_destination` supplies its exact current snapshot for a forced overwrite. Copying into a group omits project-only priority. Repeating separately approved clones implements bulk CLI workflows without granting an unbounded bulk write.

Reconciliation reads current native state only. It binds edits to the original native identity and acknowledges deletion only after a complete collection proves that identity absent. Failed permissions, incomplete pages and ambiguous observations cannot become success or trigger replay. Metadata uses the existing journal and message-dock approvals; timeline rows remain read-only. The native metadata module adds no timers, background scans, subprocesses or locks across network work.

`crates/noli-forge/tests/native_metadata.rs` covers both forges with disposable TLS providers: JSON write proposal resolution through the shared dispatcher, lifecycle requests, exact forced clones, permissions, pagination, stale snapshots, group ancestry, nullable iterations and read-only reconciliation after identity serialization. Run it with `cargo test -p noli-forge --test native_metadata`; these fixtures do not replace live-provider or packaged-app qualification.

### Projects and issue-board lifecycle

Use `resource: "projects"` to read GitHub owners, teams, projects, fields and items, including draft items and native fields that cannot be edited as custom values. Project item inventories preserve other repositories and redacted native content rather than filtering them out. GitLab requests read project boards and their native lists. GraphQL collections retain opaque `after` cursors; REST board/list requests use one-based pages. A truncated observation cannot authorize a write that needs a complete collection.

`payload.kind: "projects"` with `precondition: {"kind":"projects"}` uses the selected repository handle as its journal target. GitHub supports create, copy with optional drafts, edit title/description/readme/visibility/closed state, mark or unmark template, delete, custom field create/delete, add issues or reviews, create/edit draft items, set or clear individual custom field values, archive/unarchive/delete items, and repository/team link/unlink. `item_field` edits work for draft items and items from other repositories without fabricating a task handle; they bind the complete item and field snapshots. Existing board writes still edit fields on tasks in the selected repository. Copy approvals bind the source project, fields and item inventory, including custom and native field values. Existing-target operations bind native snapshots rather than names alone.

GitLab supports board create/edit/delete and native list create, reposition and delete. List kinds retain label, assignee, milestone or iteration IDs. The REST board-create endpoint accepts a name, so non-default scope or hidden-list settings require a separately approved board edit after creation. List position is writable; native limit metadata remains read-only. Unsupported iteration-scope changes fail explicitly instead of being omitted from a board edit.

Provider permission, membership, repository and owner checks run through the selected native account. Every delete has a destructive approval tier. A pending approval remains in the message dock; timeline rows name only the intended or confirmed change. Reconciliation performs reads, never replay. No polling or background project watcher is added. The provider fixtures and shared journal/presentation regressions are not live-provider or packaged-app qualification.

Milestone, project, field and item revision preconditions compare timestamp instants, accepting equivalent UTC offsets and fractional-second precision without ignoring any other snapshot field. Malformed revisions never match, even when both timestamp strings are identical.

Board, metadata and project cache reads and writes run on the blocking pool, with account/owner authority and cancellation checked around the work. Identical observations return a fresh online response without rewriting the durable row, revision or stored timestamps; offline reads retain the last changed observation. The cache regression drives all three resources' real online/offline handlers behind a bounded gate, checks unrelated async coordination and late cancellation/revocation, and verifies unchanged rows. A core regression checks SQLite's total-change count for repeated identical observations in each namespace.

After merging current staging on October 18, 2026, isolated Linux qualification passed 147 forge unit tests, 10 native metadata tests, 9 native project tests, 4 native board tests, 12 core cache tests, 14 durable mutation tests, the SQLite no-change regression, the gated cache-handler regression and the bounded native-entrypoint regression. UI and forge-tool contracts passed 38 tests; client, agent and wire contracts passed another 24 tests while regenerating their schemas. Locally, regenerated TypeScript contracts passed package typechecking, the approval/change suites passed 42 tests, and Svelte checking reported zero errors and zero warnings. These results cover native fixtures and source integration, not live-provider or packaged-app acceptance.
