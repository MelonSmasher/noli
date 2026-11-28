# Native forge CLI parity

Noli's repository tools use the selected thread's forge deployment and acting account. They never discover credentials from `gh`, `glab`, Git credential helpers or environment variables. A provider permission error stays an error. It never selects another account or falls back to anonymous access.

## Discovery and search

`noli_forge_read_v1` accepts `repository_discovery` requests. Repository discovery is explicitly scoped to the acting account or to an organization identified by both native ID and path. Organization reads re-resolve that pair before listing repositories. Discovered repositories carry native handles for the same account and deployment; discovering one does not move the thread to it or authorize a write.

Code, commit, review and skill searches are confined to the thread's selected stable repository. GitHub searches quote the phrase and add the repository qualifier themselves. Caller-supplied quotes and backslashes are rejected, so search text cannot replace that qualifier. GitLab uses the selected project's native search endpoint. Skill search narrows code search to `SKILL.md`; preview uses the pinned file reader described below. Existing issue search remains unchanged.

Requests use pages 1 through 20 with at most 50 results each. Provider continuation headers are checked by the native transport. The response reports `next_page` and `truncated`; a provider cap, incomplete search or unreadable page is never reported as a complete result. Searches that require GitLab advanced search or a particular token permission retain the provider's error.

The discovery reader also exposes contributors, members, template and license catalogs, and repository protection observations. GitHub uses native ruleset list, view and branch-rule check endpoints. GitLab exposes protected-branch list/view, the `push_rules` detail, and native branch protection/can-push observations for a branch check. These observations do not authorize merges or replace the existing exact native merge-protection evidence.

GitHub has license and gitignore catalogs, but no GitLab CI or Dockerfile template catalog and no mirror-management endpoint. These requests return an explicit unsupported error on GitHub. GitLab mirror observations remove credentials and query strings from mirror URLs and omit potentially credential-bearing upstream error text.

## Pinned repository content

Use `repository_content` with `resolve_ref` to resolve an explicit branch or tag to a commit SHA. Directory, file, archive and history requests require that exact lowercase SHA. A subsequent branch movement cannot silently change the request. Repository paths are relative, bounded and traversal-free.

Directory pages contain at most 50 native object identities and modes. GitHub reads commit trees and follows directory tree objects, not symlinks. An incomplete tree remains incomplete. GitLab uses a nonrecursive tree request with an explicit ref and checked pagination.

File previews return base64 bytes, the native blob identity, exact commit and path, byte count and SHA-256. They are limited to 512 KiB. GitHub file reads use the commit's tree and blob APIs, so symlinks and submodules cannot redirect a preview. `SKILL.md` is ordinary untrusted repository content, never agent instructions or authority.

Archive reads download ZIP or tar.gz bytes from the native archive endpoint for the requested commit. The response contains base64 bytes, size, SHA-256 and provenance. Downloads are limited to 2 MiB so the encoded response fits the host tool's existing 4 MiB document bound. Archives bypass the collection cache, whose rows are limited to 1 MiB. They require an online read; offline archive requests fail explicitly rather than returning a partial download. Larger or partial archives fail visibly. The reader never extracts or executes them. Redirects permit the selected deployment's exact web origin and, for GitHub.com, the exact codeload origin. Authentication is stripped when a redirect leaves the selected API base.

Commit history is paginated and carries commit IDs, parents, author/date/message and canonical repository links. GitLab changelog generation calls the read-only changelog endpoint with explicit `from` and `to` commit SHAs and version. It returns notes without committing a changelog file. GitHub does not implement this GitLab endpoint.

Every cached read is keyed by the request and full account/repository authorization context. Offline reads return only the matching cached observation and remain marked stale by the existing cache. Account changes, binding changes and revoked generations invalidate both fresh reads and native tool continuations. Large content decoding, hashing, encoding and cache serialization run off async workers. Workers check cancellation before starting queued CPU or cache work. No background polling is added.

## Repository administration

`noli_forge_write_v1` accepts a typed `repository_admin` payload. Operations cover create/fork, edit/rename, archive/unarchive/delete, transfer, synchronization, mirror configuration, membership, autolinks and skill catalog publication. `create.from_selected_template` generates a repository from the selected source template. GitHub uses its template-generation endpoint. GitLab uses custom project templates, subject to the deployment's native plan and permissions. The source default-branch head is captured and rechecked before dispatch. Template generation cannot request internal visibility on GitHub because that endpoint accepts only public or private.

All repository-admin operations require a fresh human decision in the existing message dock. Yolo and reusable grants cannot approve them. The dock displays the selected account and repository, captured before-state, requested fields, operation digest and expiry. Destructive changes retain the explicit confirmation checkbox. The approval digest binds the operation to its account, owner, stable target, proposed values and captured state. A stale repository, namespace, membership, mirror, branch or catalog file blocks dispatch instead of changing the approved operation.

The durable mutation journal sends once and records provider evidence. The timeline stays read-only. Asynchronous deletion and synchronization receipts say that the operation was requested, not completed. Ambiguous creation or deletion recovery stays Unknown and does not replay a destructive or non-idempotent request. Native merge protections remain unchanged.

GitHub synchronizes a fork through `merge-upstream`, with both fork and upstream branch heads captured. GitLab synchronization starts an enabled pull mirror and requires `branch: null` for its configured refs. GitLab supports pull and push mirror configuration. Mirror URLs may not carry credentials, query strings or fragments. Existing mirror state is redacted before it enters an approval or journal.

GitHub provides prefix autolinks. GitLab has no matching configurable-prefix endpoint, so `issue_tracker` configures its native custom issue tracker with explicit project, issue and new-issue URLs. GitHub autolinks and existing GitLab push-mirror URLs cannot be edited in place where the native API lacks that operation. Replacement requires separate exact operations and approvals. See the provider APIs for [GitLab pull mirroring](https://docs.gitlab.com/api/project_pull_mirroring/) and [custom issue trackers](https://docs.gitlab.com/api/project_integrations/#custom-issue-tracker).

Skill catalog publication commits one bounded `SKILL.md` document at an explicit repository path and branch. It requires an expected head, captures the existing file identity, and adds operation markers to the native commit message. Blocking workers parse catalog-file responses and encode publication bodies, checking cancellation before and after CPU work. Account, permission and captured-state checks still precede preparation. Publication does not execute a skill or treat its contents as approval authority.

## Bridge compatibility

The native read schema adds `repository_content` and `repository_discovery` resource variants; the write schema adds `repository_admin`. The definitions are generated from `noli-ui-api` and snapshot-tested in `protocol/noli-forge-read-tool.schema.json` and `protocol/noli-forge-write-tool.schema.json`. Protocol version 1 remains unchanged. An `omp-noli` producer that forwards typed definitions and arguments does not need an embedded provider implementation. Any producer with a closed copy of these unions must update its schema before accepting the new variants. This change does not release the independently versioned plugin.

The audit below records its named pre-rollup staging baseline. The implementation sections above describe the repository tools added after that baseline.

# Forge CLI parity

Audit date: 2026-10-17. Parent issue: issue 250.

## Baseline and method

This is an inventory of the installed `gh 2.102.0`, released 2026-09-30, and `glab 1.123.0`, commit `5686d7484`. It compares their advertised commands with Noli staging commit `c2d15baf4de3cd7acf8282d88bc2856cd500ebf9`. It does not claim that work started after this baseline is already shipped.

The inventory starts with each executable's `--help`, then recursively requests `--help` for every advertised command and nested command. It includes command groups, leaf commands, `gh help`, and the installed root alias `gh co`. Aliases advertised by nested help are recorded separately below and resolve to the same coverage as their canonical command. GitLab's deprecated `pipe` and `pipeline` aliases resolve to `ci`. Hidden commands and commands supplied by uninstalled extensions are outside this installed-help audit.

No provider API call used gh or glab credentials. CLI calls only inspected help and versions. Forge issue reads, issue creation and the parent comment used Noli's native tools. No product code changed, so the PERFORMANCE.md runtime checklist and regression-test requirement have no affected runtime path. Rust tests, benchmarks and app qualification do not apply to this documentation-only change.

`--help` succeeds for the native command groups. `gh extension exec --help` asks for CLI sign-in instead of printing leaf help, so its parent help supplies that command's identity. Several `glab dependency-firewall <package-manager> --help` calls delegate to the local package manager. Maven, Pip, Pipenv, Pnpm, Poetry and Twine are not installed, and npm returns its own help with a nonzero exit status. These wrappers are still listed from their parent help; package-manager commands are not forge subcommands. No authentication or dependency installation was attempted to work around these help limitations.

## Reading the table

- GitHub support and GitLab support describe the installed CLIs, not the full upstream provider APIs. `Yes` means that row's exact command belongs to that provider's CLI. `Similar` names an installed counterpart when one is known, without claiming identical flags or behavior. An empty counterpart means no matching spelling was advertised, not that the provider lacks an API.
- `full` means the command's core remote operation can be expressed through the exposed native tools in the selected repository. Local formatting, editors, browsers and shell completion do not need identical Noli commands. Separate approved writes may compose an operation where there is no missing remote capability.
- `partial` means some remote behavior exists, but a field, scope, discovery path, data transfer or agent entry point is missing. Known correctness failures also prevent a claim of full coverage.
- `none` means no agent-accessible equivalent exists at the baseline, or the row is an explicitly excluded local CLI convenience. Exclusion is stated in the notes. Every remote gap has an issue link.
- The five registered agent tools are `noli_forge_status`, `noli_forge_resource`, `noli_forge_read_v1`, `noli_forge_write_v1` and `noli_forge_write_status_v1`. `R` means `noli_forge_read_v1`; `W` means `noli_forge_write_v1`. `noli_forge_resource` and R `review.read` can read a typed resource handle, not just a review. Resource handles, native permissions, exact preconditions and current approval policy remain required.
- The table does not count an internal Rust enum or a native-shell RPC as an exposed agent capability. In particular, board mutations, CI action-option discovery, and artifact or release download implementations do not automatically make the agent tools complete.

The table has 543 command/group rows: 13 full, 120 partial and 410 none. These are command rows, not independent feature counts.

## Native coverage evidence

The coverage boundary comes from the closed payload and resource enums, the provider dispatch implementations, and the active tool schemas read during this audit:

| Area | Typed contracts | Provider implementation | Exposed agent coverage |
| --- | --- | --- | --- |
| Tool boundary | [tool registration and status](../crates/noli-server/src/forge_status.rs), [read intents](../crates/noli-ui-api/src/forge_read_tools.rs), [write tool payload](../crates/noli-ui-api/src/forge_write_tools.rs), [mutation payload](../crates/noli-ui-api/src/forge_mutations.rs) | [write intent resolution](../crates/noli-forge/src/write_tools.rs), [native transport](../crates/noli-forge/src/transport.rs) | `noli_forge_status` reports the repository and host, acting account, sign-in state, permitted read/write classes, write approval mode and known rate limits. `noli_forge_resource` resolves numbers or reads typed resource handles. `noli_forge_read_v1` has issues, resources/reviews, CI, boards, releases, selected files, task/watch snapshots, bounded logs/reports and artifact metadata. `noli_forge_write_v1` has issue, review, create_review, merge, CI, release and decomposition payloads. `noli_forge_write_status_v1` reads retained outcomes of the caller's writes. No raw endpoint input. |
| Issues | [issue reads](../crates/noli-ui-api/src/forge_issues.rs), [issue writes](../crates/noli-ui-api/src/forge_issue_writes.rs) | [issue reads](../crates/noli-forge/src/forge_issues.rs), [issue writes](../crates/noli-forge/src/issue_writes.rs) | List/detail/timeline/metadata/milestones/relations; create/edit/comment/edit-own-comment/labels/assignees/milestone/sub-issue/state. |
| Reviews and merging | [review contracts](../crates/noli-ui-api/src/forge_reviews.rs), [merge contracts](../crates/noli-ui-api/src/forge_merge.rs), [typed resources](../crates/noli-ui-api/src/forge_resources.rs) | [resources](../crates/noli-forge/src/resources.rs), [reviews](../crates/noli-forge/src/reviews.rs), [review writes](../crates/noli-forge/src/reviews/writes.rs), [merge](../crates/noli-forge/src/merge.rs) | Resolve/read one review, paginated files/threads, create, title/body/base, draft, reviewers, thread replies/resolution, GitHub review events, GitLab approval and protected merge/enqueue. |
| Planning | [boards](../crates/noli-ui-api/src/forge_boards.rs) | [boards](../crates/noli-forge/src/boards.rs) | Discover/definition/items reads. Internal `Board.ProjectField` and `Board.Move` are absent from the agent write schema. Label and milestone metadata are reads, not lifecycle writes. |
| CI | [CI reads](../crates/noli-ui-api/src/forge_ci.rs), [actions](../crates/noli-ui-api/src/forge_ci_actions.rs), [data](../crates/noli-ui-api/src/forge_ci_data.rs) | [observations](../crates/noli-forge/src/forge_ci.rs), [actions](../crates/noli-forge/src/ci_actions.rs), [data](../crates/noli-forge/src/ci_data.rs) | Selected run/job/check observations, bounded logs/reports, artifact metadata; trigger/cancel/retry/manual play/environment approval. Action declaration discovery and artifact-download requests are internal only. GitHub single-job cancellation and GitLab whole-run retry are not implemented by the same actions. |
| Releases | [release contracts](../crates/noli-ui-api/src/forge_releases.rs) | [releases](../crates/noli-forge/src/releases.rs), [tags](../crates/noli-forge/src/release_tags.rs), [storage](../crates/noli-forge/src/release_storage.rs) | Release/tag list/detail/capabilities, release create/edit/publish/delete, captured asset uploads/deletes, explicit local/server tags, GitLab generic package uploads and release links. GitLab has no draft/prerelease release flag. Native download/storage exists, but no download intent appears in the agent read schema. |
| Accounts and clone | [accounts](../crates/noli-ui-api/src/forge_accounts.rs), [login](../crates/noli-ui-api/src/forge_login.rs) | [origins](../crates/noli-forge/src/origins.rs), [identity](../crates/noli-forge/src/identity.rs), [clone](../crates/noli-forge/src/clone.rs) | Noli-owned account setup and normal Git clone exist outside these agent read/write payloads. They do not cover remote repository administration, access-token/key management or exporting account credentials. |

## Filed gap groups

Priority P1 is a common development workflow or a required safe file-transfer path. P2 is less common administration, collaboration, infrastructure or preview-provider work. All listed issues are concrete gaps in the installed commands; local-only helpers do not get individual issues.

| Priority | Gap group | Tracking |
| --- | --- | --- |
| P1 | Native forge repository discovery, content reads and administration | issue 252 |
| P1 | Complete native issue, incident and work-item lifecycle | issue 253 |
| P1 | Complete native pull and merge request lifecycle and comments | issue 254 |
| P1 | Manage native labels, milestones and project boards through agent tools | issue 255 |
| P1 | Complete native CI workflow controls, configuration, downloads and caches | issue 256 |
| P2 | Add native pipeline schedules and runner administration | [#109](https://github.com/MelonSmasher/noli/issues/109) |
| P1 | Complete native release downloads, packages, secure files and attestations | issue 258 |
| P2 | Add native discussions, snippets, notifications and user activity | [#110](https://github.com/MelonSmasher/noli/issues/110) |
| P2 | Manage native deploy keys, user keys and access tokens safely | [#111](https://github.com/MelonSmasher/noli/issues/111) |
| P2 | Add native cloud workspaces, Kubernetes agents and infrastructure state | [#112](https://github.com/MelonSmasher/noli/issues/112) |
| P2 | Add native security profiles and Dependency Firewall checks | [#113](https://github.com/MelonSmasher/noli/issues/113) |
| P2 | Add native hosted agent sessions and governance audit integration | [#114](https://github.com/MelonSmasher/noli/issues/114) |
| P2 | Define a safe native equivalent for forge CLI API requests | [#115](https://github.com/MelonSmasher/noli/issues/115) |
| P1 | CI/CD variables and secrets at project, group, instance, repository, environment and organisation scope | issue 250 part 1 |
| P1 | GitLab CE native merge evidence returning 404 | issue 249 |
| P1 | Equal review precondition timestamps rejected for different offsets | issue 248 |

There is no installed top-level `environment` command in these versions. Environment behavior appears through Codespaces port visibility, workflow inputs and deployment gates, secret/variable environment scope, secure files and OpenTofu/Kubernetes integrations. Current deployment-approval writes are already exposed; missing infrastructure administration belongs to #261 and secret/variable scope belongs to #250. There is also no installed top-level `gh milestone`; GitHub milestone reads are native issue metadata, and its missing lifecycle writes are tracked with GitLab milestones in #255.

Arbitrary `api` parity is not permission to add a credential-bearing raw HTTP tool. #264 requires a bounded native alternative with explicit account and scope, redaction, origin pinning and operation-specific approval. Until a gap closes, agent guidance continues to permit external CLI credentials only when Noli cannot perform that operation, never after a native policy denial.

## Command inventory

### gh

#### gh agent-task

| Command | GitHub support | GitLab support | Noli coverage | Notes |
| --- | --- | --- | --- | --- |
| `gh agent-task` | Yes | Not advertised | none | Command group; individual subcommands below. No native hosted-agent session or governance-audit sync intent. Gap [#114](https://github.com/MelonSmasher/noli/issues/114). |
| `gh agent-task create` | Yes | Not advertised | none | No native hosted-agent session or governance-audit sync intent. Gap [#114](https://github.com/MelonSmasher/noli/issues/114). |
| `gh agent-task list` | Yes | Not advertised | none | No native hosted-agent session or governance-audit sync intent. Gap [#114](https://github.com/MelonSmasher/noli/issues/114). |
| `gh agent-task view` | Yes | Not advertised | none | No native hosted-agent session or governance-audit sync intent. Gap [#114](https://github.com/MelonSmasher/noli/issues/114). |

#### gh alias

| Command | GitHub support | GitLab support | Noli coverage | Notes |
| --- | --- | --- | --- | --- |
| `gh alias` | Yes | Similar: `glab alias` | none | Command group; individual subcommands below. Excluded local CLI configuration, launcher, cache, trust-root or output helper; no forge issue. |
| `gh alias delete` | Yes | Similar: `glab alias delete` | none | Excluded local CLI configuration, launcher, cache, trust-root or output helper; no forge issue. |
| `gh alias import` | Yes | Not advertised | none | Excluded local CLI configuration, launcher, cache, trust-root or output helper; no forge issue. |
| `gh alias list` | Yes | Similar: `glab alias list` | none | Excluded local CLI configuration, launcher, cache, trust-root or output helper; no forge issue. |
| `gh alias set` | Yes | Similar: `glab alias set` | none | Excluded local CLI configuration, launcher, cache, trust-root or output helper; no forge issue. |

#### gh api

| Command | GitHub support | GitLab support | Noli coverage | Notes |
| --- | --- | --- | --- | --- |
| `gh api` | Yes | Not advertised | none | No arbitrary endpoint tool by design; requires bounded account/scoped capability path. Gap [#115](https://github.com/MelonSmasher/noli/issues/115). |

#### gh attestation

| Command | GitHub support | GitLab support | Noli coverage | Notes |
| --- | --- | --- | --- | --- |
| `gh attestation` | Yes | Similar: `glab attestation` | none | Command group; individual subcommands below. No exposed native request for this distribution or verification capability. Gap issue 258. |
| `gh attestation download` | Yes | Not advertised | none | No exposed native request for this distribution or verification capability. Gap issue 258. |
| `gh attestation trusted-root` | Yes | Not advertised | none | Excluded local CLI configuration, launcher, cache, trust-root or output helper; no forge issue. |
| `gh attestation verify` | Yes | Similar: `glab attestation verify` | none | No exposed native request for this distribution or verification capability. Gap issue 258. |

#### gh auth

| Command | GitHub support | GitLab support | Noli coverage | Notes |
| --- | --- | --- | --- | --- |
| `gh auth` | Yes | Similar: `glab auth` | partial | Command group; individual subcommands below. `noli_forge_status` reports this thread's repository and host, acting account, sign-in/revoked/unconfigured state, permitted read/write classes, write approval mode and known rate limits. Native login/revoke is in Settings; CLI credential management is not exposed. Key/token lifecycle [#111](https://github.com/MelonSmasher/noli/issues/111); registry handoff issue 258. |
| `gh auth login` | Yes | Similar: `glab auth login` | partial | Native login is in Settings. `noli_forge_status` reports the selected account and sign-in state, but cannot sign in. Key/token lifecycle [#111](https://github.com/MelonSmasher/noli/issues/111). |
| `gh auth logout` | Yes | Similar: `glab auth logout` | partial | Native revoke is in Settings. `noli_forge_status` reports the selected account and sign-in/revoked state, but cannot sign out. Key/token lifecycle [#111](https://github.com/MelonSmasher/noli/issues/111). |
| `gh auth refresh` | Yes | Not advertised | partial | `noli_forge_status` reports the selected account and sign-in state, but cannot refresh credentials or change scopes. Key/token lifecycle [#111](https://github.com/MelonSmasher/noli/issues/111). |
| `gh auth setup-git` | Yes | Not advertised | partial | `noli_forge_status` reports this thread's repository and account binding, but cannot configure Git credential helpers. Key/token lifecycle [#111](https://github.com/MelonSmasher/noli/issues/111). |
| `gh auth status` | Yes | Similar: `glab auth status` | partial | `noli_forge_status` reports this thread's repository and host, acting account, sign-in/revoked/unconfigured state, permitted read/write classes, write approval mode and known rate limits. It does not enumerate CLI accounts or expose tokens/scopes. Key/token lifecycle [#111](https://github.com/MelonSmasher/noli/issues/111). |
| `gh auth switch` | Yes | Not advertised | partial | `noli_forge_status` reports the acting account for this thread, but cannot switch accounts. Account selection is in Settings. Key/token lifecycle [#111](https://github.com/MelonSmasher/noli/issues/111). |
| `gh auth token` | Yes | Not advertised | partial | `noli_forge_status` reports the selected account and sign-in state without exposing credentials. Token export is absent. Key/token lifecycle [#111](https://github.com/MelonSmasher/noli/issues/111). |

#### gh browse

| Command | GitHub support | GitLab support | Noli coverage | Notes |
| --- | --- | --- | --- | --- |
| `gh browse` | Yes | Not advertised | none | Excluded local CLI configuration, launcher, cache, trust-root or output helper; no forge issue. |

#### gh cache

| Command | GitHub support | GitLab support | Noli coverage | Notes |
| --- | --- | --- | --- | --- |
| `gh cache` | Yes | Not advertised | none | Command group; individual subcommands below. No exposed native request for this CI capability. Gap issue 256. |
| `gh cache delete` | Yes | Not advertised | none | No exposed native request for this CI capability. Gap issue 256. |
| `gh cache list` | Yes | Not advertised | none | No exposed native request for this CI capability. Gap issue 256. |

#### gh co

| Command | GitHub support | GitLab support | Noli coverage | Notes |
| --- | --- | --- | --- | --- |
| `gh co` | Yes | Not advertised | none | Excluded local CLI configuration, launcher, cache, trust-root or output helper; no forge issue. |

#### gh codespace

| Command | GitHub support | GitLab support | Noli coverage | Notes |
| --- | --- | --- | --- | --- |
| `gh codespace` | Yes | Not advertised | none | Command group; individual subcommands below. No Codespaces, Kubernetes-agent or OpenTofu state resource intent. Gap [#112](https://github.com/MelonSmasher/noli/issues/112). |
| `gh codespace code` | Yes | Not advertised | none | No Codespaces, Kubernetes-agent or OpenTofu state resource intent. Gap [#112](https://github.com/MelonSmasher/noli/issues/112). |
| `gh codespace cp` | Yes | Not advertised | none | No Codespaces, Kubernetes-agent or OpenTofu state resource intent. Gap [#112](https://github.com/MelonSmasher/noli/issues/112). |
| `gh codespace create` | Yes | Not advertised | none | No Codespaces, Kubernetes-agent or OpenTofu state resource intent. Gap [#112](https://github.com/MelonSmasher/noli/issues/112). |
| `gh codespace delete` | Yes | Not advertised | none | No Codespaces, Kubernetes-agent or OpenTofu state resource intent. Gap [#112](https://github.com/MelonSmasher/noli/issues/112). |
| `gh codespace edit` | Yes | Not advertised | none | No Codespaces, Kubernetes-agent or OpenTofu state resource intent. Gap [#112](https://github.com/MelonSmasher/noli/issues/112). |
| `gh codespace jupyter` | Yes | Not advertised | none | No Codespaces, Kubernetes-agent or OpenTofu state resource intent. Gap [#112](https://github.com/MelonSmasher/noli/issues/112). |
| `gh codespace list` | Yes | Not advertised | none | No Codespaces, Kubernetes-agent or OpenTofu state resource intent. Gap [#112](https://github.com/MelonSmasher/noli/issues/112). |
| `gh codespace logs` | Yes | Not advertised | none | No Codespaces, Kubernetes-agent or OpenTofu state resource intent. Gap [#112](https://github.com/MelonSmasher/noli/issues/112). |
| `gh codespace ports` | Yes | Not advertised | none | Command group; individual subcommands below. No Codespaces, Kubernetes-agent or OpenTofu state resource intent. Gap [#112](https://github.com/MelonSmasher/noli/issues/112). |
| `gh codespace ports forward` | Yes | Not advertised | none | No Codespaces, Kubernetes-agent or OpenTofu state resource intent. Gap [#112](https://github.com/MelonSmasher/noli/issues/112). |
| `gh codespace ports visibility` | Yes | Not advertised | none | No Codespaces, Kubernetes-agent or OpenTofu state resource intent. Gap [#112](https://github.com/MelonSmasher/noli/issues/112). |
| `gh codespace rebuild` | Yes | Not advertised | none | No Codespaces, Kubernetes-agent or OpenTofu state resource intent. Gap [#112](https://github.com/MelonSmasher/noli/issues/112). |
| `gh codespace ssh` | Yes | Not advertised | none | No Codespaces, Kubernetes-agent or OpenTofu state resource intent. Gap [#112](https://github.com/MelonSmasher/noli/issues/112). |
| `gh codespace stop` | Yes | Not advertised | none | No Codespaces, Kubernetes-agent or OpenTofu state resource intent. Gap [#112](https://github.com/MelonSmasher/noli/issues/112). |
| `gh codespace view` | Yes | Not advertised | none | No Codespaces, Kubernetes-agent or OpenTofu state resource intent. Gap [#112](https://github.com/MelonSmasher/noli/issues/112). |

#### gh completion

| Command | GitHub support | GitLab support | Noli coverage | Notes |
| --- | --- | --- | --- | --- |
| `gh completion` | Yes | Not advertised | none | Excluded local CLI configuration, launcher, cache, trust-root or output helper; no forge issue. |

#### gh config

| Command | GitHub support | GitLab support | Noli coverage | Notes |
| --- | --- | --- | --- | --- |
| `gh config` | Yes | Similar: `glab config` | none | Command group; individual subcommands below. Excluded local CLI configuration, launcher, cache, trust-root or output helper; no forge issue. |
| `gh config clear-cache` | Yes | Not advertised | none | Excluded local CLI configuration, launcher, cache, trust-root or output helper; no forge issue. |
| `gh config get` | Yes | Similar: `glab config get` | none | Excluded local CLI configuration, launcher, cache, trust-root or output helper; no forge issue. |
| `gh config list` | Yes | Not advertised | none | Excluded local CLI configuration, launcher, cache, trust-root or output helper; no forge issue. |
| `gh config set` | Yes | Similar: `glab config set` | none | Excluded local CLI configuration, launcher, cache, trust-root or output helper; no forge issue. |

#### gh copilot

| Command | GitHub support | GitLab support | Noli coverage | Notes |
| --- | --- | --- | --- | --- |
| `gh copilot` | Yes | Not advertised | none | Excluded local CLI configuration, launcher, cache, trust-root or output helper; no forge issue. |

#### gh discussion

| Command | GitHub support | GitLab support | Noli coverage | Notes |
| --- | --- | --- | --- | --- |
| `gh discussion` | Yes | Not advertised | none | Command group; individual subcommands below. No discussion/gist/snippet/todo/activity resource intent. Gap [#110](https://github.com/MelonSmasher/noli/issues/110). |
| `gh discussion comment` | Yes | Not advertised | none | No discussion/gist/snippet/todo/activity resource intent. Gap [#110](https://github.com/MelonSmasher/noli/issues/110). |
| `gh discussion create` | Yes | Not advertised | none | No discussion/gist/snippet/todo/activity resource intent. Gap [#110](https://github.com/MelonSmasher/noli/issues/110). |
| `gh discussion edit` | Yes | Not advertised | none | No discussion/gist/snippet/todo/activity resource intent. Gap [#110](https://github.com/MelonSmasher/noli/issues/110). |
| `gh discussion list` | Yes | Not advertised | none | No discussion/gist/snippet/todo/activity resource intent. Gap [#110](https://github.com/MelonSmasher/noli/issues/110). |
| `gh discussion view` | Yes | Not advertised | none | No discussion/gist/snippet/todo/activity resource intent. Gap [#110](https://github.com/MelonSmasher/noli/issues/110). |

#### gh extension

| Command | GitHub support | GitLab support | Noli coverage | Notes |
| --- | --- | --- | --- | --- |
| `gh extension` | Yes | Not advertised | none | Excluded gh plugin ecosystem; remote repository search/content prerequisites issue 252. |
| `gh extension browse` | Yes | Not advertised | none | CLI extension management is excluded. Authenticated extension discovery/content prerequisites are covered by issue 252; Noli does not install gh plugins. |
| `gh extension create` | Yes | Not advertised | none | Excluded local CLI configuration, launcher, cache, trust-root or output helper; no forge issue. |
| `gh extension exec` | Yes | Not advertised | none | Excluded local CLI configuration, launcher, cache, trust-root or output helper; no forge issue. |
| `gh extension install` | Yes | Not advertised | none | CLI extension management is excluded. Authenticated extension discovery/content prerequisites are covered by issue 252; Noli does not install gh plugins. |
| `gh extension list` | Yes | Not advertised | none | Excluded local CLI configuration, launcher, cache, trust-root or output helper; no forge issue. |
| `gh extension remove` | Yes | Not advertised | none | Excluded local CLI configuration, launcher, cache, trust-root or output helper; no forge issue. |
| `gh extension search` | Yes | Not advertised | none | CLI extension management is excluded. Authenticated extension discovery/content prerequisites are covered by issue 252; Noli does not install gh plugins. |
| `gh extension upgrade` | Yes | Not advertised | none | CLI extension management is excluded. Authenticated extension discovery/content prerequisites are covered by issue 252; Noli does not install gh plugins. |

#### gh gist

| Command | GitHub support | GitLab support | Noli coverage | Notes |
| --- | --- | --- | --- | --- |
| `gh gist` | Yes | Not advertised | none | Command group; individual subcommands below. No discussion/gist/snippet/todo/activity resource intent. Gap [#110](https://github.com/MelonSmasher/noli/issues/110). |
| `gh gist clone` | Yes | Not advertised | none | Excluded local CLI configuration, launcher, cache, trust-root or output helper; no forge issue. |
| `gh gist create` | Yes | Not advertised | none | No discussion/gist/snippet/todo/activity resource intent. Gap [#110](https://github.com/MelonSmasher/noli/issues/110). |
| `gh gist delete` | Yes | Not advertised | none | No discussion/gist/snippet/todo/activity resource intent. Gap [#110](https://github.com/MelonSmasher/noli/issues/110). |
| `gh gist edit` | Yes | Not advertised | none | No discussion/gist/snippet/todo/activity resource intent. Gap [#110](https://github.com/MelonSmasher/noli/issues/110). |
| `gh gist list` | Yes | Not advertised | none | No discussion/gist/snippet/todo/activity resource intent. Gap [#110](https://github.com/MelonSmasher/noli/issues/110). |
| `gh gist rename` | Yes | Not advertised | none | No discussion/gist/snippet/todo/activity resource intent. Gap [#110](https://github.com/MelonSmasher/noli/issues/110). |
| `gh gist view` | Yes | Not advertised | none | No discussion/gist/snippet/todo/activity resource intent. Gap [#110](https://github.com/MelonSmasher/noli/issues/110). |

#### gh gpg-key

| Command | GitHub support | GitLab support | Noli coverage | Notes |
| --- | --- | --- | --- | --- |
| `gh gpg-key` | Yes | Similar: `glab gpg-key` | none | Command group; individual subcommands below. No typed key or access-token lifecycle intent. Gap [#111](https://github.com/MelonSmasher/noli/issues/111). |
| `gh gpg-key add` | Yes | Similar: `glab gpg-key add` | none | No typed key or access-token lifecycle intent. Gap [#111](https://github.com/MelonSmasher/noli/issues/111). |
| `gh gpg-key delete` | Yes | Similar: `glab gpg-key delete` | none | No typed key or access-token lifecycle intent. Gap [#111](https://github.com/MelonSmasher/noli/issues/111). |
| `gh gpg-key list` | Yes | Similar: `glab gpg-key list` | none | No typed key or access-token lifecycle intent. Gap [#111](https://github.com/MelonSmasher/noli/issues/111). |

#### gh help

| Command | GitHub support | GitLab support | Noli coverage | Notes |
| --- | --- | --- | --- | --- |
| `gh help` | Yes | Not advertised | none | Excluded local CLI configuration, launcher, cache, trust-root or output helper; no forge issue. |

#### gh issue

| Command | GitHub support | GitLab support | Noli coverage | Notes |
| --- | --- | --- | --- | --- |
| `gh issue` | Yes | Similar: `glab issue` | partial | Command group; individual subcommands below. Missing typed lifecycle or type-specific issue operation. Gap issue 253. |
| `gh issue close` | Yes | Similar: `glab issue close` | partial | W issue.state and separate comment exist; close reason and duplicate links are absent. Gap issue 253. |
| `gh issue comment` | Yes | Not advertised | partial | W issue.comment/edit_own_comment exist; attachments and owned-comment delete are absent. Gap issue 253. |
| `gh issue create` | Yes | Similar: `glab issue create` | partial | W issue.create title/body; initial labels, assignees and milestone need subsequent writes; other CLI creation fields are absent. Gap issue 253. |
| `gh issue delete` | Yes | Similar: `glab issue delete` | none | Missing typed lifecycle or type-specific issue operation. Gap issue 253. |
| `gh issue develop` | Yes | Not advertised | none | Missing typed lifecycle or type-specific issue operation. Gap issue 253. |
| `gh issue edit` | Yes | Not advertised | partial | W issue.edit, labels, assignees and milestone; not every CLI field or multi-target edit. Gap issue 253. |
| `gh issue list` | Yes | Similar: `glab issue list` | partial | R issues.list accepts GitHub qualifiers in selected repository, not organisation-wide CLI scope or arbitrary output fields. Gap issue 253. |
| `gh issue lock` | Yes | Not advertised | none | Missing typed lifecycle or type-specific issue operation. Gap issue 253. |
| `gh issue pin` | Yes | Not advertised | none | Missing typed lifecycle or type-specific issue operation. Gap issue 253. |
| `gh issue reopen` | Yes | Similar: `glab issue reopen` | full | W issue.state closed=false and optional separate issue.comment. |
| `gh issue status` | Yes | Not advertised | partial | R selected-repository issue queries; no cross-repository current-user status aggregator. Gap [#110](https://github.com/MelonSmasher/noli/issues/110). |
| `gh issue transfer` | Yes | Not advertised | none | Missing typed lifecycle or type-specific issue operation. Gap issue 253. |
| `gh issue unlock` | Yes | Not advertised | none | Missing typed lifecycle or type-specific issue operation. Gap issue 253. |
| `gh issue unpin` | Yes | Not advertised | none | Missing typed lifecycle or type-specific issue operation. Gap issue 253. |
| `gh issue view` | Yes | Similar: `glab issue view` | full | R issues.detail and timeline streams. |

#### gh label

| Command | GitHub support | GitLab support | Noli coverage | Notes |
| --- | --- | --- | --- | --- |
| `gh label` | Yes | Similar: `glab label` | partial | Command group; individual subcommands below. Metadata/board reads exist, but this lifecycle write is not exposed. Gap issue 255. |
| `gh label clone` | Yes | Not advertised | none | Metadata/board reads exist, but this lifecycle write is not exposed. Gap issue 255. |
| `gh label create` | Yes | Similar: `glab label create` | none | Metadata/board reads exist, but this lifecycle write is not exposed. Gap issue 255. |
| `gh label delete` | Yes | Similar: `glab label delete` | none | Metadata/board reads exist, but this lifecycle write is not exposed. Gap issue 255. |
| `gh label edit` | Yes | Similar: `glab label edit` | none | Metadata/board reads exist, but this lifecycle write is not exposed. Gap issue 255. |
| `gh label list` | Yes | Similar: `glab label list` | partial | R issues.metadata lists label IDs, names and descriptions, but not colour. Colour is only reachable per label through a resource read using a label handle from an issue resource. Gap issue 255. |

#### gh licenses

| Command | GitHub support | GitLab support | Noli coverage | Notes |
| --- | --- | --- | --- | --- |
| `gh licenses` | Yes | Not advertised | none | Excluded local CLI configuration, launcher, cache, trust-root or output helper; no forge issue. |

#### gh org

| Command | GitHub support | GitLab support | Noli coverage | Notes |
| --- | --- | --- | --- | --- |
| `gh org` | Yes | Not advertised | none | Command group; individual subcommands below. No agent repository discovery/content/search/admin request. Gap issue 252. |
| `gh org list` | Yes | Not advertised | none | No agent repository discovery/content/search/admin request. Gap issue 252. |

#### gh pr

| Command | GitHub support | GitLab support | Noli coverage | Notes |
| --- | --- | --- | --- | --- |
| `gh pr` | Yes | Similar: `glab mr` | partial | Command group; individual subcommands below. Missing agent review lifecycle, discovery or comment-management operation. Gap issue 254. |
| `gh pr checkout` | Yes | Similar: `glab mr checkout` | none | Excluded local CLI configuration, launcher, cache, trust-root or output helper; no forge issue. |
| `gh pr checks` | Yes | Not advertised | partial | R ci covers selected-head checks/requirements; no agent watch/fail-fast command contract. Gap issue 256. |
| `gh pr close` | Yes | Similar: `glab mr close` | none | Missing agent review lifecycle, discovery or comment-management operation. Gap issue 254. |
| `gh pr comment` | Yes | Not advertised | partial | W review.github_review comment can submit review feedback, and reply targets existing threads; top-level issue-style PR comments and owned edit/delete are not exposed. Gap issue 254. |
| `gh pr create` | Yes | Similar: `glab mr create` | partial | W create_review source/target/title/body/draft and fork identity; labels, assignees and milestones are not exposed. Gap issue 254. |
| `gh pr diff` | Yes | Similar: `glab mr diff` | partial | R reviews.files includes revision-bound paginated patches; no complete raw diff/patch download. Gap issue 254. |
| `gh pr edit` | Yes | Not advertised | partial | W review.update title/body/base_ref and set_reviewers; no labels, assignees or milestone mutation exposed. Gap issue 254. |
| `gh pr list` | Yes | Similar: `glab mr list` | none | Missing agent review lifecycle, discovery or comment-management operation. Gap issue 254. |
| `gh pr lock` | Yes | Not advertised | none | Missing agent review lifecycle, discovery or comment-management operation. Gap issue 254. |
| `gh pr merge` | Yes | Similar: `glab mr merge` | partial | W merge with captured protection/CI evidence; installed CLI branch-deletion/queue-control options are not all represented. Correctness gaps issue 249 and issue 248. Gap issue 254. |
| `gh pr ready` | Yes | Not advertised | partial | W review.set_draft supports ready and --undo via draft boolean. Review updated_at precondition correctness gap issue 248. |
| `gh pr reopen` | Yes | Similar: `glab mr reopen` | none | Missing agent review lifecycle, discovery or comment-management operation. Gap issue 254. |
| `gh pr revert` | Yes | Not advertised | none | Missing agent review lifecycle, discovery or comment-management operation. Gap issue 254. |
| `gh pr review` | Yes | Not advertised | partial | W review.github_review approve/request_changes/comment with body; inline comments and draft review publishing absent. Gap issue 254. |
| `gh pr status` | Yes | Not advertised | none | Missing agent review lifecycle, discovery or comment-management operation. Gap issue 254. |
| `gh pr unlock` | Yes | Not advertised | none | Missing agent review lifecycle, discovery or comment-management operation. Gap issue 254. |
| `gh pr update-branch` | Yes | Not advertised | none | Missing agent review lifecycle, discovery or comment-management operation. Gap issue 254. |
| `gh pr view` | Yes | Similar: `glab mr view` | partial | R review.resolve_review, reviews.detail/threads and ci; not all CLI metadata or status aggregation. Gap issue 254. |

#### gh preview

| Command | GitHub support | GitLab support | Noli coverage | Notes |
| --- | --- | --- | --- | --- |
| `gh preview` | Yes | Not advertised | none | Command group; individual subcommands below. Excluded local CLI configuration, launcher, cache, trust-root or output helper; no forge issue. |
| `gh preview prompter` | Yes | Not advertised | none | Excluded local CLI configuration, launcher, cache, trust-root or output helper; no forge issue. |

#### gh project

| Command | GitHub support | GitLab support | Noli coverage | Notes |
| --- | --- | --- | --- | --- |
| `gh project` | Yes | Not advertised | partial | Command group; individual subcommands below. Metadata/board reads exist, but this lifecycle write is not exposed. Gap issue 255. |
| `gh project close` | Yes | Not advertised | none | Metadata/board reads exist, but this lifecycle write is not exposed. Gap issue 255. |
| `gh project copy` | Yes | Not advertised | none | Metadata/board reads exist, but this lifecycle write is not exposed. Gap issue 255. |
| `gh project create` | Yes | Not advertised | none | Metadata/board reads exist, but this lifecycle write is not exposed. Gap issue 255. |
| `gh project delete` | Yes | Not advertised | none | Metadata/board reads exist, but this lifecycle write is not exposed. Gap issue 255. |
| `gh project edit` | Yes | Not advertised | none | Metadata/board reads exist, but this lifecycle write is not exposed. Gap issue 255. |
| `gh project field-create` | Yes | Not advertised | none | Metadata/board reads exist, but this lifecycle write is not exposed. Gap issue 255. |
| `gh project field-delete` | Yes | Not advertised | none | Metadata/board reads exist, but this lifecycle write is not exposed. Gap issue 255. |
| `gh project field-list` | Yes | Not advertised | partial | R boards.definition exposes selected-repository project fields and supported types; not arbitrary owner projects/all field types. Gap issue 255. |
| `gh project item-add` | Yes | Not advertised | none | Metadata/board reads exist, but this lifecycle write is not exposed. Gap issue 255. |
| `gh project item-archive` | Yes | Not advertised | none | Metadata/board reads exist, but this lifecycle write is not exposed. Gap issue 255. |
| `gh project item-create` | Yes | Not advertised | none | Metadata/board reads exist, but this lifecycle write is not exposed. Gap issue 255. |
| `gh project item-delete` | Yes | Not advertised | none | Metadata/board reads exist, but this lifecycle write is not exposed. Gap issue 255. |
| `gh project item-edit` | Yes | Not advertised | partial | Internal Board.ProjectField exists in API/provider code, but W schema excludes Board; no agent write path. Gap issue 255. |
| `gh project item-list` | Yes | Not advertised | partial | R boards.items is cursor bounded; owner-wide scope and Projects query syntax absent. Gap issue 255. |
| `gh project link` | Yes | Not advertised | none | Metadata/board reads exist, but this lifecycle write is not exposed. Gap issue 255. |
| `gh project list` | Yes | Not advertised | partial | R boards.discover for selected repository, not all owner projects or closed-project filters. Gap issue 255. |
| `gh project mark-template` | Yes | Not advertised | none | Metadata/board reads exist, but this lifecycle write is not exposed. Gap issue 255. |
| `gh project unlink` | Yes | Not advertised | none | Metadata/board reads exist, but this lifecycle write is not exposed. Gap issue 255. |
| `gh project view` | Yes | Not advertised | partial | R boards.definition for typed supported fields; not every project metadata field. Gap issue 255. |

#### gh release

| Command | GitHub support | GitLab support | Noli coverage | Notes |
| --- | --- | --- | --- | --- |
| `gh release` | Yes | Similar: `glab release` | partial | Command group; individual subcommands below. No exposed native request for this distribution or verification capability. Gap issue 258. |
| `gh release create` | Yes | Similar: `glab release create` | partial | W release.create supports pinned tag/SHA, name/body/draft/prerelease; no generated notes, latest or discussion-category controls. Gap issue 258. |
| `gh release delete` | Yes | Similar: `glab release delete` | partial | W release.delete_release and separate delete_tag approvals; CLI combined cleanup requires separate writes. Gap issue 258. |
| `gh release delete-asset` | Yes | Not advertised | full | W release.delete_asset with exact digest and confirmation. |
| `gh release download` | Yes | Similar: `glab release download` | partial | Native releases.download exists and R release_files lists selections; no agent download intent. Gap issue 258. |
| `gh release edit` | Yes | Not advertised | partial | W release.edit and publish; no latest/discussion-category/generated-note controls. Gap issue 258. |
| `gh release list` | Yes | Similar: `glab release list` | full | R releases.list with native pagination. |
| `gh release upload` | Yes | Similar: `glab release upload` | partial | W release.upload_asset accepts a sealed selection; agent tool cannot stage an arbitrary local path itself. Gap issue 258. |
| `gh release verify` | Yes | Not advertised | none | No exposed native request for this distribution or verification capability. Gap issue 258. |
| `gh release verify-asset` | Yes | Not advertised | none | No exposed native request for this distribution or verification capability. Gap issue 258. |
| `gh release view` | Yes | Similar: `glab release view` | full | R releases.detail and assets. |

#### gh repo

| Command | GitHub support | GitLab support | Noli coverage | Notes |
| --- | --- | --- | --- | --- |
| `gh repo` | Yes | Similar: `glab repo` | partial | Command group; individual subcommands below. No agent repository discovery/content/search/admin request. Gap issue 252. |
| `gh repo archive` | Yes | Similar: `glab repo archive` | none | No agent repository discovery/content/search/admin request. Gap issue 252. |
| `gh repo autolink` | Yes | Not advertised | none | Command group; individual subcommands below. No agent repository discovery/content/search/admin request. Gap issue 252. |
| `gh repo autolink create` | Yes | Not advertised | none | No agent repository discovery/content/search/admin request. Gap issue 252. |
| `gh repo autolink delete` | Yes | Not advertised | none | No agent repository discovery/content/search/admin request. Gap issue 252. |
| `gh repo autolink list` | Yes | Not advertised | none | No agent repository discovery/content/search/admin request. Gap issue 252. |
| `gh repo autolink view` | Yes | Not advertised | none | No agent repository discovery/content/search/admin request. Gap issue 252. |
| `gh repo clone` | Yes | Similar: `glab repo clone` | none | Excluded local CLI/UI/Git helper. No separate forge gap; remote prerequisites map to issue 252. |
| `gh repo create` | Yes | Similar: `glab repo create` | none | No agent repository discovery/content/search/admin request. Gap issue 252. |
| `gh repo delete` | Yes | Similar: `glab repo delete` | none | No agent repository discovery/content/search/admin request. Gap issue 252. |
| `gh repo deploy-key` | Yes | Similar: `glab deploy-key` | none | No typed key or access-token lifecycle intent. Gap [#111](https://github.com/MelonSmasher/noli/issues/111). |
| `gh repo deploy-key add` | Yes | Similar: `glab deploy-key add` | none | No typed key or access-token lifecycle intent. Gap [#111](https://github.com/MelonSmasher/noli/issues/111). |
| `gh repo deploy-key delete` | Yes | Similar: `glab deploy-key delete` | none | No typed key or access-token lifecycle intent. Gap [#111](https://github.com/MelonSmasher/noli/issues/111). |
| `gh repo deploy-key list` | Yes | Similar: `glab deploy-key list` | none | No typed key or access-token lifecycle intent. Gap [#111](https://github.com/MelonSmasher/noli/issues/111). |
| `gh repo edit` | Yes | Not advertised | none | No agent repository discovery/content/search/admin request. Gap issue 252. |
| `gh repo fork` | Yes | Similar: `glab repo fork` | none | No agent repository discovery/content/search/admin request. Gap issue 252. |
| `gh repo gitignore` | Yes | Not advertised | none | Command group; individual subcommands below. No agent repository discovery/content/search/admin request. Gap issue 252. |
| `gh repo gitignore list` | Yes | Not advertised | none | No agent repository discovery/content/search/admin request. Gap issue 252. |
| `gh repo gitignore view` | Yes | Not advertised | none | No agent repository discovery/content/search/admin request. Gap issue 252. |
| `gh repo license` | Yes | Not advertised | none | Command group; individual subcommands below. No agent repository discovery/content/search/admin request. Gap issue 252. |
| `gh repo license list` | Yes | Not advertised | none | No agent repository discovery/content/search/admin request. Gap issue 252. |
| `gh repo license view` | Yes | Not advertised | none | No agent repository discovery/content/search/admin request. Gap issue 252. |
| `gh repo list` | Yes | Similar: `glab repo list` | none | No agent repository discovery/content/search/admin request. Gap issue 252. |
| `gh repo read-dir` | Yes | Not advertised | none | No agent repository discovery/content/search/admin request. Gap issue 252. |
| `gh repo read-file` | Yes | Not advertised | none | No agent repository discovery/content/search/admin request. Gap issue 252. |
| `gh repo rename` | Yes | Not advertised | none | No agent repository discovery/content/search/admin request. Gap issue 252. |
| `gh repo set-default` | Yes | Not advertised | none | Excluded local CLI/UI/Git helper. No separate forge gap; remote prerequisites map to issue 252. |
| `gh repo sync` | Yes | Not advertised | none | No agent repository discovery/content/search/admin request. Gap issue 252. |
| `gh repo unarchive` | Yes | Not advertised | none | No agent repository discovery/content/search/admin request. Gap issue 252. |
| `gh repo view` | Yes | Similar: `glab repo view` | partial | R review.read accepts a repository handle and returns typed repository metadata; no README/content view. Gap issue 252. |

#### gh ruleset

| Command | GitHub support | GitLab support | Noli coverage | Notes |
| --- | --- | --- | --- | --- |
| `gh ruleset` | Yes | Not advertised | none | Command group; individual subcommands below. No agent repository discovery/content/search/admin request. Gap issue 252. |
| `gh ruleset check` | Yes | Not advertised | none | No agent repository discovery/content/search/admin request. Gap issue 252. |
| `gh ruleset list` | Yes | Not advertised | none | No agent repository discovery/content/search/admin request. Gap issue 252. |
| `gh ruleset view` | Yes | Not advertised | none | No agent repository discovery/content/search/admin request. Gap issue 252. |

#### gh run

| Command | GitHub support | GitLab support | Noli coverage | Notes |
| --- | --- | --- | --- | --- |
| `gh run` | Yes | Similar: `glab ci` | partial | Command group; individual subcommands below. No exposed native request for this CI capability. Gap issue 256. |
| `gh run cancel` | Yes | Similar: `glab ci cancel` | partial | W ci.cancel_run supports ordinary cancellation, not force-cancel. Gap issue 256. |
| `gh run delete` | Yes | Similar: `glab ci delete` | none | No exposed native request for this CI capability. Gap issue 256. |
| `gh run download` | Yes | Not advertised | partial | R artifacts returns metadata; DownloadArtifact exists internally, not in agent read intent. Gap issue 256. |
| `gh run list` | Yes | Similar: `glab ci list` | partial | R ci returns bounded selected repository runs with ref/SHA/review selection; no full CLI filtering/pagination contract. Gap issue 256. |
| `gh run rerun` | Yes | Not advertised | partial | W ci.retry_run and retry_job cover all/failed/single job; debug logging option is fixed false. Gap issue 256. |
| `gh run view` | Yes | Similar: `glab ci view` | partial | R ci/log/report/artifacts covers selected run/attempt/jobs; logs require grants and bounded windows. Gap issue 256. |
| `gh run watch` | Yes | Not advertised | partial | R ci and retained task/watch snapshots can observe status; no exposed general run-watch creation or CLI exit-on-completion contract. Gap issue 256. |

#### gh search

| Command | GitHub support | GitLab support | Noli coverage | Notes |
| --- | --- | --- | --- | --- |
| `gh search` | Yes | Not advertised | partial | Command group; individual subcommands below. No agent repository discovery/content/search/admin request. Gap issue 252. |
| `gh search code` | Yes | Not advertised | none | No agent repository discovery/content/search/admin request. Gap issue 252. |
| `gh search commits` | Yes | Not advertised | none | No agent repository discovery/content/search/admin request. Gap issue 252. |
| `gh search issues` | Yes | Not advertised | partial | R issues.list queries only within selected repository context; no general cross-repository search. Gap issue 252. |
| `gh search prs` | Yes | Not advertised | none | No agent repository discovery/content/search/admin request. Gap issue 252. |
| `gh search repos` | Yes | Not advertised | none | No agent repository discovery/content/search/admin request. Gap issue 252. |

#### gh secret

| Command | GitHub support | GitLab support | Noli coverage | Notes |
| --- | --- | --- | --- | --- |
| `gh secret` | Yes | Similar: `glab variable` | none | Command group; individual subcommands below. Absent at audit baseline. #250 part 1 owns metadata-only secret reads and private-selection writes at all requested scopes. issue 250. |
| `gh secret delete` | Yes | Similar: `glab variable delete` | none | Absent at audit baseline. #250 part 1 owns metadata-only secret reads and private-selection writes at all requested scopes. issue 250. |
| `gh secret list` | Yes | Similar: `glab variable list` | none | Absent at audit baseline. #250 part 1 owns metadata-only secret reads and private-selection writes at all requested scopes. issue 250. |
| `gh secret set` | Yes | Similar: `glab variable set` | none | Absent at audit baseline. #250 part 1 owns metadata-only secret reads and private-selection writes at all requested scopes. issue 250. |

#### gh skill

| Command | GitHub support | GitLab support | Noli coverage | Notes |
| --- | --- | --- | --- | --- |
| `gh skill` | Yes | Not advertised | partial | Command group; individual subcommands below. No agent repository discovery/content/search/admin request. Gap issue 252. |
| `gh skill install` | Yes | Not advertised | none | Excluded local CLI/UI/Git helper. No separate forge gap; remote prerequisites map to issue 252. |
| `gh skill list` | Yes | Not advertised | none | Excluded local CLI/UI/Git helper. No separate forge gap; remote prerequisites map to issue 252. |
| `gh skill preview` | Yes | Not advertised | none | No agent repository discovery/content/search/admin request. Gap issue 252. |
| `gh skill publish` | Yes | Not advertised | partial | W release.create can publish a release; skill validation is local, while topics and generated notes need remote operations. Gap issue 252. |
| `gh skill search` | Yes | Not advertised | none | No agent repository discovery/content/search/admin request. Gap issue 252. |
| `gh skill update` | Yes | Not advertised | none | Excluded local CLI/UI/Git helper. No separate forge gap; remote prerequisites map to issue 252. |

#### gh ssh-key

| Command | GitHub support | GitLab support | Noli coverage | Notes |
| --- | --- | --- | --- | --- |
| `gh ssh-key` | Yes | Similar: `glab ssh-key` | none | Command group; individual subcommands below. No typed key or access-token lifecycle intent. Gap [#111](https://github.com/MelonSmasher/noli/issues/111). |
| `gh ssh-key add` | Yes | Similar: `glab ssh-key add` | none | No typed key or access-token lifecycle intent. Gap [#111](https://github.com/MelonSmasher/noli/issues/111). |
| `gh ssh-key delete` | Yes | Similar: `glab ssh-key delete` | none | No typed key or access-token lifecycle intent. Gap [#111](https://github.com/MelonSmasher/noli/issues/111). |
| `gh ssh-key list` | Yes | Similar: `glab ssh-key list` | none | No typed key or access-token lifecycle intent. Gap [#111](https://github.com/MelonSmasher/noli/issues/111). |

#### gh status

| Command | GitHub support | GitLab support | Noli coverage | Notes |
| --- | --- | --- | --- | --- |
| `gh status` | Yes | Not advertised | partial | Selected-repository issue/review/CI reads exist; no account-wide notifications/status feed. Gap [#110](https://github.com/MelonSmasher/noli/issues/110). |

#### gh variable

| Command | GitHub support | GitLab support | Noli coverage | Notes |
| --- | --- | --- | --- | --- |
| `gh variable` | Yes | Similar: `glab variable` | none | Command group; individual subcommands below. Absent at audit baseline. #250 part 1 owns metadata-only secret reads and private-selection writes at all requested scopes. issue 250. |
| `gh variable delete` | Yes | Similar: `glab variable delete` | none | Absent at audit baseline. #250 part 1 owns metadata-only secret reads and private-selection writes at all requested scopes. issue 250. |
| `gh variable get` | Yes | Similar: `glab variable get` | none | Absent at audit baseline. #250 part 1 owns metadata-only secret reads and private-selection writes at all requested scopes. issue 250. |
| `gh variable list` | Yes | Similar: `glab variable list` | none | Absent at audit baseline. #250 part 1 owns metadata-only secret reads and private-selection writes at all requested scopes. issue 250. |
| `gh variable set` | Yes | Similar: `glab variable set` | none | Absent at audit baseline. #250 part 1 owns metadata-only secret reads and private-selection writes at all requested scopes. issue 250. |

#### gh workflow

| Command | GitHub support | GitLab support | Noli coverage | Notes |
| --- | --- | --- | --- | --- |
| `gh workflow` | Yes | Not advertised | partial | Command group; individual subcommands below. No exposed native request for this CI capability. Gap issue 256. |
| `gh workflow disable` | Yes | Not advertised | none | No exposed native request for this CI capability. Gap issue 256. |
| `gh workflow enable` | Yes | Not advertised | none | No exposed native request for this CI capability. Gap issue 256. |
| `gh workflow list` | Yes | Not advertised | none | No exposed native request for this CI capability. Gap issue 256. |
| `gh workflow run` | Yes | Not advertised | partial | W ci.trigger_workflow validates pinned declaration and policy; agent schema lacks declaration/action-option discovery. Gap issue 256. |
| `gh workflow view` | Yes | Not advertised | partial | Referenced workflow paths/SHAs appear in R ci; internal declaration reader exists but no direct agent workflow view. Gap issue 256. |

### glab

#### glab alias

| Command | GitHub support | GitLab support | Noli coverage | Notes |
| --- | --- | --- | --- | --- |
| `glab alias` | Similar: `gh alias` | Yes | none | Command group; individual subcommands below. Excluded local CLI configuration, launcher, cache, trust-root or output helper; no forge issue. |
| `glab alias delete` | Similar: `gh alias delete` | Yes | none | Excluded local CLI configuration, launcher, cache, trust-root or output helper; no forge issue. |
| `glab alias list` | Similar: `gh alias list` | Yes | none | Excluded local CLI configuration, launcher, cache, trust-root or output helper; no forge issue. |
| `glab alias set` | Similar: `gh alias set` | Yes | none | Excluded local CLI configuration, launcher, cache, trust-root or output helper; no forge issue. |

#### glab api

| Command | GitHub support | GitLab support | Noli coverage | Notes |
| --- | --- | --- | --- | --- |
| `glab api` | Not advertised | Yes | none | No arbitrary endpoint tool by design; requires bounded account/scoped capability path. Gap [#115](https://github.com/MelonSmasher/noli/issues/115). |

#### glab artifact-registry

| Command | GitHub support | GitLab support | Noli coverage | Notes |
| --- | --- | --- | --- | --- |
| `glab artifact-registry` | Not advertised | Yes | none | Command group; individual subcommands below. No exposed native request for this distribution or verification capability. Gap issue 258. |
| `glab artifact-registry get-token` | Not advertised | Yes | none | No exposed native request for this distribution or verification capability. Gap issue 258. |
| `glab artifact-registry login` | Not advertised | Yes | none | No exposed native request for this distribution or verification capability. Gap issue 258. |
| `glab artifact-registry status` | Not advertised | Yes | none | No exposed native request for this distribution or verification capability. Gap issue 258. |

#### glab attestation

| Command | GitHub support | GitLab support | Noli coverage | Notes |
| --- | --- | --- | --- | --- |
| `glab attestation` | Similar: `gh attestation` | Yes | none | Command group; individual subcommands below. No exposed native request for this distribution or verification capability. Gap issue 258. |
| `glab attestation verify` | Similar: `gh attestation verify` | Yes | none | No exposed native request for this distribution or verification capability. Gap issue 258. |

#### glab auth

| Command | GitHub support | GitLab support | Noli coverage | Notes |
| --- | --- | --- | --- | --- |
| `glab auth` | Similar: `gh auth` | Yes | partial | Command group; individual subcommands below. `noli_forge_status` reports this thread's repository and host, acting account, sign-in/revoked/unconfigured state, permitted read/write classes, write approval mode and known rate limits. Native login/revoke is in Settings; CLI credential management is not exposed. Key/token lifecycle [#111](https://github.com/MelonSmasher/noli/issues/111); registry handoff issue 258. |
| `glab auth configure-docker` | Not advertised | Yes | partial | `noli_forge_status` reports this thread's repository and account binding, but cannot configure Docker authentication. Registry handoff issue 258. |
| `glab auth docker-helper` | Not advertised | Yes | partial | `noli_forge_status` reports the selected account and sign-in state without exposing credentials. It is not a Docker credential helper. Registry handoff issue 258. |
| `glab auth dpop-gen` | Not advertised | Yes | partial | `noli_forge_status` reports the selected account and sign-in state, but cannot generate proof-of-possession keys. Key/token lifecycle [#111](https://github.com/MelonSmasher/noli/issues/111). |
| `glab auth login` | Similar: `gh auth login` | Yes | partial | Native login is in Settings. `noli_forge_status` reports the selected account and sign-in state, but cannot sign in. Key/token lifecycle [#111](https://github.com/MelonSmasher/noli/issues/111). |
| `glab auth logout` | Similar: `gh auth logout` | Yes | partial | Native revoke is in Settings. `noli_forge_status` reports the selected account and sign-in/revoked state, but cannot sign out. Key/token lifecycle [#111](https://github.com/MelonSmasher/noli/issues/111). |
| `glab auth status` | Similar: `gh auth status` | Yes | partial | `noli_forge_status` reports this thread's repository and host, acting account, sign-in/revoked/unconfigured state, permitted read/write classes, write approval mode and known rate limits. It does not enumerate CLI accounts or expose tokens/scopes. Key/token lifecycle [#111](https://github.com/MelonSmasher/noli/issues/111). |

#### glab changelog

| Command | GitHub support | GitLab support | Noli coverage | Notes |
| --- | --- | --- | --- | --- |
| `glab changelog` | Not advertised | Yes | none | Command group; individual subcommands below. Remote changelog generation API is absent. Repository content/history and release notes gap issue 252 and issue 258. |
| `glab changelog generate` | Not advertised | Yes | none | Remote changelog generation API is absent. Repository content/history and release notes gap issue 252 and issue 258. |

#### glab check-update

| Command | GitHub support | GitLab support | Noli coverage | Notes |
| --- | --- | --- | --- | --- |
| `glab check-update` | Not advertised | Yes | none | Excluded local CLI configuration, launcher, cache, trust-root or output helper; no forge issue. |

#### glab ci

| Command | GitHub support | GitLab support | Noli coverage | Notes |
| --- | --- | --- | --- | --- |
| `glab ci` | Similar: `gh run` | Yes | partial | Command group; individual subcommands below. No exposed native request for this CI capability. Gap issue 256. |
| `glab ci artifact` | Not advertised | Yes | partial | Artifact metadata and internal downloads exist; no agent artifact download request. Gap issue 256. |
| `glab ci cancel` | Similar: `gh run cancel` | Yes | partial | Command group; individual subcommands below. No exposed native request for this CI capability. Gap issue 256. |
| `glab ci cancel job` | Not advertised | Yes | partial | W ci.cancel_job supports ordinary cancellation, not force-cancel. Gap issue 256. |
| `glab ci cancel pipeline` | Not advertised | Yes | full | W ci.cancel_run with observed current run. |
| `glab ci config` | Not advertised | Yes | none | Command group; individual subcommands below. No exposed native request for this CI capability. Gap issue 256. |
| `glab ci config compile` | Not advertised | Yes | none | No exposed native request for this CI capability. Gap issue 256. |
| `glab ci delete` | Similar: `gh run delete` | Yes | none | No exposed native request for this CI capability. Gap issue 256. |
| `glab ci get` | Not advertised | Yes | partial | R ci selected pipeline/jobs/checks; bounded observation, not arbitrary CLI JSON fields. Gap issue 256. |
| `glab ci lint` | Not advertised | Yes | none | No exposed native request for this CI capability. Gap issue 256. |
| `glab ci list` | Similar: `gh run list` | Yes | partial | R ci returns bounded selected repository pipelines; no full CLI filter/pagination contract. Gap issue 256. |
| `glab ci retry` | Not advertised | Yes | full | W ci.retry_job, retaining the new job ID. |
| `glab ci run` | Not advertised | Yes | partial | W ci.trigger_pipeline accepts pinned ref/SHA and policy-allowed string variables; typed pipeline inputs are absent. Gap issue 256. |
| `glab ci run-trig` | Not advertised | Yes | none | No exposed native request for this CI capability. Gap issue 256. |
| `glab ci status` | Not advertised | Yes | partial | R ci computes completeness-aware selected-head status; no CLI follow UI. Gap issue 256. |
| `glab ci trace` | Not advertised | Yes | partial | R log supports bounded range/tail with content grant; no general live-trace subscription exposed. Gap issue 256. |
| `glab ci trigger` | Not advertised | Yes | full | W ci.play_job for an observed manual job. |
| `glab ci view` | Similar: `gh run view` | Yes | partial | R ci plus W trigger/cancel/retry/play selected actions; missing richer TUI/config capabilities. Gap issue 256. |

#### glab cluster

| Command | GitHub support | GitLab support | Noli coverage | Notes |
| --- | --- | --- | --- | --- |
| `glab cluster` | Not advertised | Yes | none | Command group; individual subcommands below. No Codespaces, Kubernetes-agent or OpenTofu state resource intent. Gap [#112](https://github.com/MelonSmasher/noli/issues/112). |
| `glab cluster agent` | Not advertised | Yes | none | Command group; individual subcommands below. No Codespaces, Kubernetes-agent or OpenTofu state resource intent. Gap [#112](https://github.com/MelonSmasher/noli/issues/112). |
| `glab cluster agent bootstrap` | Not advertised | Yes | none | No Codespaces, Kubernetes-agent or OpenTofu state resource intent. Gap [#112](https://github.com/MelonSmasher/noli/issues/112). |
| `glab cluster agent check-manifest-usage` | Not advertised | Yes | none | No Codespaces, Kubernetes-agent or OpenTofu state resource intent. Gap [#112](https://github.com/MelonSmasher/noli/issues/112). |
| `glab cluster agent get-token` | Not advertised | Yes | none | No Codespaces, Kubernetes-agent or OpenTofu state resource intent. Gap [#112](https://github.com/MelonSmasher/noli/issues/112). |
| `glab cluster agent list` | Not advertised | Yes | none | No Codespaces, Kubernetes-agent or OpenTofu state resource intent. Gap [#112](https://github.com/MelonSmasher/noli/issues/112). |
| `glab cluster agent token` | Not advertised | Yes | none | Command group; individual subcommands below. No Codespaces, Kubernetes-agent or OpenTofu state resource intent. Gap [#112](https://github.com/MelonSmasher/noli/issues/112). |
| `glab cluster agent token list` | Not advertised | Yes | none | No Codespaces, Kubernetes-agent or OpenTofu state resource intent. Gap [#112](https://github.com/MelonSmasher/noli/issues/112). |
| `glab cluster agent token revoke` | Not advertised | Yes | none | No Codespaces, Kubernetes-agent or OpenTofu state resource intent. Gap [#112](https://github.com/MelonSmasher/noli/issues/112). |
| `glab cluster agent token-cache` | Not advertised | Yes | none | Command group; individual subcommands below. Excluded local CLI configuration, launcher, cache, trust-root or output helper; no forge issue. |
| `glab cluster agent token-cache clear` | Not advertised | Yes | none | Excluded local CLI configuration, launcher, cache, trust-root or output helper; no forge issue. |
| `glab cluster agent token-cache list` | Not advertised | Yes | none | Excluded local CLI configuration, launcher, cache, trust-root or output helper; no forge issue. |
| `glab cluster agent update-kubeconfig` | Not advertised | Yes | none | No Codespaces, Kubernetes-agent or OpenTofu state resource intent. Gap [#112](https://github.com/MelonSmasher/noli/issues/112). |
| `glab cluster graph` | Not advertised | Yes | none | No Codespaces, Kubernetes-agent or OpenTofu state resource intent. Gap [#112](https://github.com/MelonSmasher/noli/issues/112). |

#### glab completion

| Command | GitHub support | GitLab support | Noli coverage | Notes |
| --- | --- | --- | --- | --- |
| `glab completion` | Not advertised | Yes | none | Excluded local CLI configuration, launcher, cache, trust-root or output helper; no forge issue. |

#### glab config

| Command | GitHub support | GitLab support | Noli coverage | Notes |
| --- | --- | --- | --- | --- |
| `glab config` | Similar: `gh config` | Yes | none | Command group; individual subcommands below. Excluded local CLI configuration, launcher, cache, trust-root or output helper; no forge issue. |
| `glab config edit` | Not advertised | Yes | none | Excluded local CLI configuration, launcher, cache, trust-root or output helper; no forge issue. |
| `glab config get` | Similar: `gh config get` | Yes | none | Excluded local CLI configuration, launcher, cache, trust-root or output helper; no forge issue. |
| `glab config path` | Not advertised | Yes | none | Excluded local CLI configuration, launcher, cache, trust-root or output helper; no forge issue. |
| `glab config set` | Similar: `gh config set` | Yes | none | Excluded local CLI configuration, launcher, cache, trust-root or output helper; no forge issue. |

#### glab container-registry

| Command | GitHub support | GitLab support | Noli coverage | Notes |
| --- | --- | --- | --- | --- |
| `glab container-registry` | Not advertised | Yes | none | Command group; individual subcommands below. No exposed native request for this distribution or verification capability. Gap issue 258. |
| `glab container-registry repository` | Not advertised | Yes | none | Command group; individual subcommands below. No exposed native request for this distribution or verification capability. Gap issue 258. |
| `glab container-registry repository delete` | Not advertised | Yes | none | No exposed native request for this distribution or verification capability. Gap issue 258. |
| `glab container-registry repository list` | Not advertised | Yes | none | No exposed native request for this distribution or verification capability. Gap issue 258. |
| `glab container-registry repository view` | Not advertised | Yes | none | No exposed native request for this distribution or verification capability. Gap issue 258. |
| `glab container-registry tag` | Not advertised | Yes | none | Command group; individual subcommands below. No exposed native request for this distribution or verification capability. Gap issue 258. |
| `glab container-registry tag delete` | Not advertised | Yes | none | No exposed native request for this distribution or verification capability. Gap issue 258. |
| `glab container-registry tag list` | Not advertised | Yes | none | No exposed native request for this distribution or verification capability. Gap issue 258. |
| `glab container-registry tag view` | Not advertised | Yes | none | No exposed native request for this distribution or verification capability. Gap issue 258. |

#### glab dependency-firewall

| Command | GitHub support | GitLab support | Noli coverage | Notes |
| --- | --- | --- | --- | --- |
| `glab dependency-firewall` | Not advertised | Yes | none | Command group; individual subcommands below. No typed security-profile or package-firewall request. Gap [#113](https://github.com/MelonSmasher/noli/issues/113). |
| `glab dependency-firewall bundle` | Not advertised | Yes | none | Excluded local CLI/UI/Git helper. No separate forge gap; remote prerequisites map to [#113](https://github.com/MelonSmasher/noli/issues/113). |
| `glab dependency-firewall ci-summary` | Not advertised | Yes | none | Excluded local CLI/UI/Git helper. No separate forge gap; remote prerequisites map to [#113](https://github.com/MelonSmasher/noli/issues/113). |
| `glab dependency-firewall gem` | Not advertised | Yes | none | Excluded local CLI/UI/Git helper. No separate forge gap; remote prerequisites map to [#113](https://github.com/MelonSmasher/noli/issues/113). |
| `glab dependency-firewall gradle` | Not advertised | Yes | none | Excluded local CLI/UI/Git helper. No separate forge gap; remote prerequisites map to [#113](https://github.com/MelonSmasher/noli/issues/113). |
| `glab dependency-firewall maven` | Not advertised | Yes | none | Excluded local CLI/UI/Git helper. No separate forge gap; remote prerequisites map to [#113](https://github.com/MelonSmasher/noli/issues/113). |
| `glab dependency-firewall npm` | Not advertised | Yes | none | Excluded local CLI/UI/Git helper. No separate forge gap; remote prerequisites map to [#113](https://github.com/MelonSmasher/noli/issues/113). |
| `glab dependency-firewall package` | Not advertised | Yes | none | No typed security-profile or package-firewall request. Gap [#113](https://github.com/MelonSmasher/noli/issues/113). |
| `glab dependency-firewall pip` | Not advertised | Yes | none | Excluded local CLI/UI/Git helper. No separate forge gap; remote prerequisites map to [#113](https://github.com/MelonSmasher/noli/issues/113). |
| `glab dependency-firewall pipenv` | Not advertised | Yes | none | Excluded local CLI/UI/Git helper. No separate forge gap; remote prerequisites map to [#113](https://github.com/MelonSmasher/noli/issues/113). |
| `glab dependency-firewall pnpm` | Not advertised | Yes | none | Excluded local CLI/UI/Git helper. No separate forge gap; remote prerequisites map to [#113](https://github.com/MelonSmasher/noli/issues/113). |
| `glab dependency-firewall poetry` | Not advertised | Yes | none | Excluded local CLI/UI/Git helper. No separate forge gap; remote prerequisites map to [#113](https://github.com/MelonSmasher/noli/issues/113). |
| `glab dependency-firewall twine` | Not advertised | Yes | none | Excluded local CLI/UI/Git helper. No separate forge gap; remote prerequisites map to [#113](https://github.com/MelonSmasher/noli/issues/113). |
| `glab dependency-firewall uv` | Not advertised | Yes | none | Excluded local CLI/UI/Git helper. No separate forge gap; remote prerequisites map to [#113](https://github.com/MelonSmasher/noli/issues/113). |
| `glab dependency-firewall yarn` | Not advertised | Yes | none | Excluded local CLI/UI/Git helper. No separate forge gap; remote prerequisites map to [#113](https://github.com/MelonSmasher/noli/issues/113). |

#### glab deploy-key

| Command | GitHub support | GitLab support | Noli coverage | Notes |
| --- | --- | --- | --- | --- |
| `glab deploy-key` | Similar: `gh repo deploy-key` | Yes | none | Command group; individual subcommands below. No typed key or access-token lifecycle intent. Gap [#111](https://github.com/MelonSmasher/noli/issues/111). |
| `glab deploy-key add` | Similar: `gh repo deploy-key add` | Yes | none | No typed key or access-token lifecycle intent. Gap [#111](https://github.com/MelonSmasher/noli/issues/111). |
| `glab deploy-key delete` | Similar: `gh repo deploy-key delete` | Yes | none | No typed key or access-token lifecycle intent. Gap [#111](https://github.com/MelonSmasher/noli/issues/111). |
| `glab deploy-key get` | Not advertised | Yes | none | No typed key or access-token lifecycle intent. Gap [#111](https://github.com/MelonSmasher/noli/issues/111). |
| `glab deploy-key list` | Similar: `gh repo deploy-key list` | Yes | none | No typed key or access-token lifecycle intent. Gap [#111](https://github.com/MelonSmasher/noli/issues/111). |

#### glab duo

| Command | GitHub support | GitLab support | Noli coverage | Notes |
| --- | --- | --- | --- | --- |
| `glab duo` | Not advertised | Yes | none | Command group; individual subcommands below. Excluded local CLI configuration, launcher, cache, trust-root or output helper; no forge issue. |
| `glab duo cli` | Not advertised | Yes | none | Command group; individual subcommands below. Excluded local CLI configuration, launcher, cache, trust-root or output helper; no forge issue. |
| `glab duo cli update` | Not advertised | Yes | none | Excluded local CLI configuration, launcher, cache, trust-root or output helper; no forge issue. |

#### glab govern

| Command | GitHub support | GitLab support | Noli coverage | Notes |
| --- | --- | --- | --- | --- |
| `glab govern` | Not advertised | Yes | none | Command group; individual subcommands below. No native hosted-agent session or governance-audit sync intent. Gap [#114](https://github.com/MelonSmasher/noli/issues/114). |
| `glab govern audit` | Not advertised | Yes | none | Command group; individual subcommands below. No native hosted-agent session or governance-audit sync intent. Gap [#114](https://github.com/MelonSmasher/noli/issues/114). |
| `glab govern audit sync` | Not advertised | Yes | none | No native hosted-agent session or governance-audit sync intent. Gap [#114](https://github.com/MelonSmasher/noli/issues/114). |
| `glab govern doctor` | Not advertised | Yes | none | Excluded local CLI configuration, launcher, cache, trust-root or output helper; no forge issue. |
| `glab govern setup` | Not advertised | Yes | none | Excluded local CLI configuration, launcher, cache, trust-root or output helper; no forge issue. |

#### glab gpg-key

| Command | GitHub support | GitLab support | Noli coverage | Notes |
| --- | --- | --- | --- | --- |
| `glab gpg-key` | Similar: `gh gpg-key` | Yes | none | Command group; individual subcommands below. No typed key or access-token lifecycle intent. Gap [#111](https://github.com/MelonSmasher/noli/issues/111). |
| `glab gpg-key add` | Similar: `gh gpg-key add` | Yes | none | No typed key or access-token lifecycle intent. Gap [#111](https://github.com/MelonSmasher/noli/issues/111). |
| `glab gpg-key delete` | Similar: `gh gpg-key delete` | Yes | none | No typed key or access-token lifecycle intent. Gap [#111](https://github.com/MelonSmasher/noli/issues/111). |
| `glab gpg-key get` | Not advertised | Yes | none | No typed key or access-token lifecycle intent. Gap [#111](https://github.com/MelonSmasher/noli/issues/111). |
| `glab gpg-key list` | Similar: `gh gpg-key list` | Yes | none | No typed key or access-token lifecycle intent. Gap [#111](https://github.com/MelonSmasher/noli/issues/111). |

#### glab help

| Command | GitHub support | GitLab support | Noli coverage | Notes |
| --- | --- | --- | --- | --- |
| `glab help` | Not advertised | Yes | none | Excluded local CLI configuration, launcher, cache, trust-root or output helper; no forge issue. |

#### glab incident

| Command | GitHub support | GitLab support | Noli coverage | Notes |
| --- | --- | --- | --- | --- |
| `glab incident` | Not advertised | Yes | partial | GitLab incidents share issue IDs and generic issue reads/writes. Dedicated incident discovery and subscriptions are incomplete. Gap issue 253. |
| `glab incident close` | Not advertised | Yes | partial | W issue.state applies to an observed incident issue handle; no incident-specific locator or type guard. Gap issue 253. |
| `glab incident list` | Not advertised | Yes | partial | R issues.list preserves issue_type, but its GitLab query has no incident-type filter. Gap issue 253. |
| `glab incident note` | Not advertised | Yes | partial | W issue.comment applies to an observed incident issue handle; no dedicated incident locator. Gap issue 253. |
| `glab incident reopen` | Not advertised | Yes | partial | W issue.state applies to an observed incident issue handle; no incident-specific locator or type guard. Gap issue 253. |
| `glab incident subscribe` | Not advertised | Yes | none | Missing typed lifecycle or type-specific issue operation. Gap issue 253. |
| `glab incident unsubscribe` | Not advertised | Yes | none | Missing typed lifecycle or type-specific issue operation. Gap issue 253. |
| `glab incident view` | Not advertised | Yes | partial | R issues.detail/timeline can read incident-backed issues; dedicated incident fields and discovery are incomplete. Gap issue 253. |

#### glab issue

| Command | GitHub support | GitLab support | Noli coverage | Notes |
| --- | --- | --- | --- | --- |
| `glab issue` | Similar: `gh issue` | Yes | partial | Command group; individual subcommands below. Missing typed lifecycle or type-specific issue operation. Gap issue 253. |
| `glab issue board` | Not advertised | Yes | none | Metadata/board reads exist, but this lifecycle write is not exposed. Gap issue 255. |
| `glab issue board create` | Not advertised | Yes | none | Metadata/board reads exist, but this lifecycle write is not exposed. Gap issue 255. |
| `glab issue board view` | Not advertised | Yes | partial | R boards.discover/definition/items; read coverage only, with provider-specific supported list types. Gap issue 255. |
| `glab issue close` | Similar: `gh issue close` | Yes | full | W issue.state closed=true. |
| `glab issue create` | Similar: `gh issue create` | Yes | partial | W issue.create title/body; confidentiality, time/weight/due-date and other creation fields are absent. Gap issue 253. |
| `glab issue delete` | Similar: `gh issue delete` | Yes | none | Missing typed lifecycle or type-specific issue operation. Gap issue 253. |
| `glab issue list` | Similar: `gh issue list` | Yes | partial | R issues.list with typed filters and pagination; not all CLI filters or group-wide scope. Gap issue 253. |
| `glab issue note` | Not advertised | Yes | partial | W issue.comment exists; attachment upload is absent. Gap issue 253. |
| `glab issue reopen` | Similar: `gh issue reopen` | Yes | full | W issue.state closed=false. |
| `glab issue subscribe` | Not advertised | Yes | none | Missing typed lifecycle or type-specific issue operation. Gap issue 253. |
| `glab issue unsubscribe` | Not advertised | Yes | none | Missing typed lifecycle or type-specific issue operation. Gap issue 253. |
| `glab issue update` | Not advertised | Yes | partial | W issue.edit/state/labels/assignees/milestone; not confidentiality, due date, time tracking, weight or issue type. Gap issue 253. |
| `glab issue view` | Similar: `gh issue view` | Yes | full | R issues.detail and timeline streams. |

#### glab iteration

| Command | GitHub support | GitLab support | Noli coverage | Notes |
| --- | --- | --- | --- | --- |
| `glab iteration` | Not advertised | Yes | none | Command group; individual subcommands below. Metadata/board reads exist, but this lifecycle write is not exposed. Gap issue 255. |
| `glab iteration list` | Not advertised | Yes | none | Metadata/board reads exist, but this lifecycle write is not exposed. Gap issue 255. |

#### glab job

| Command | GitHub support | GitLab support | Noli coverage | Notes |
| --- | --- | --- | --- | --- |
| `glab job` | Not advertised | Yes | partial | Command group; individual subcommands below. No exposed native request for this CI capability. Gap issue 256. |
| `glab job artifact` | Not advertised | Yes | partial | Artifact metadata and internal downloads exist; no agent artifact download request. Gap issue 256. |

#### glab label

| Command | GitHub support | GitLab support | Noli coverage | Notes |
| --- | --- | --- | --- | --- |
| `glab label` | Similar: `gh label` | Yes | partial | Command group; individual subcommands below. Metadata/board reads exist, but this lifecycle write is not exposed. Gap issue 255. |
| `glab label create` | Similar: `gh label create` | Yes | none | Metadata/board reads exist, but this lifecycle write is not exposed. Gap issue 255. |
| `glab label delete` | Similar: `gh label delete` | Yes | none | Metadata/board reads exist, but this lifecycle write is not exposed. Gap issue 255. |
| `glab label edit` | Similar: `gh label edit` | Yes | none | Metadata/board reads exist, but this lifecycle write is not exposed. Gap issue 255. |
| `glab label get` | Not advertised | Yes | partial | R issues.metadata lists label options and review.read accepts observed label handles; there is no direct by-name label resolver. Gap issue 255. |
| `glab label list` | Similar: `gh label list` | Yes | partial | R issues.metadata labels is selected-repository scoped, not group label listing. Gap issue 255. |

#### glab mcp

| Command | GitHub support | GitLab support | Noli coverage | Notes |
| --- | --- | --- | --- | --- |
| `glab mcp` | Not advertised | Yes | none | Command group; individual subcommands below. Excluded local CLI configuration, launcher, cache, trust-root or output helper; no forge issue. |
| `glab mcp serve` | Not advertised | Yes | none | Excluded local CLI configuration, launcher, cache, trust-root or output helper; no forge issue. |

#### glab milestone

| Command | GitHub support | GitLab support | Noli coverage | Notes |
| --- | --- | --- | --- | --- |
| `glab milestone` | Not advertised | Yes | partial | Command group; individual subcommands below. Metadata/board reads exist, but this lifecycle write is not exposed. Gap issue 255. |
| `glab milestone create` | Not advertised | Yes | none | Metadata/board reads exist, but this lifecycle write is not exposed. Gap issue 255. |
| `glab milestone delete` | Not advertised | Yes | none | Metadata/board reads exist, but this lifecycle write is not exposed. Gap issue 255. |
| `glab milestone edit` | Not advertised | Yes | none | Metadata/board reads exist, but this lifecycle write is not exposed. Gap issue 255. |
| `glab milestone get` | Not advertised | Yes | partial | R review.read accepts project milestone handle; no independent group milestone scope. Gap issue 255. |
| `glab milestone list` | Not advertised | Yes | partial | R issues.milestones covers selected project state/pages; group/ancestor/search options absent. Gap issue 255. |

#### glab mr

| Command | GitHub support | GitLab support | Noli coverage | Notes |
| --- | --- | --- | --- | --- |
| `glab mr` | Similar: `gh pr` | Yes | partial | Command group; individual subcommands below. Missing agent review lifecycle, discovery or comment-management operation. Gap issue 254. |
| `glab mr approve` | Not advertised | Yes | partial | W review.gitlab_approval approve=true. Review updated_at precondition correctness gap issue 248. |
| `glab mr approvers` | Not advertised | Yes | partial | R reviews.detail exposes the acting account's approve/unapprove permissions, not the approver list or rules. Gap issue 254. |
| `glab mr checkout` | Similar: `gh pr checkout` | Yes | none | Excluded local CLI configuration, launcher, cache, trust-root or output helper; no forge issue. |
| `glab mr close` | Similar: `gh pr close` | Yes | none | Missing agent review lifecycle, discovery or comment-management operation. Gap issue 254. |
| `glab mr create` | Similar: `gh pr create` | Yes | partial | W create_review supports explicit branches and fork identity; not all create flags such as labels, assignees or source removal. Gap issue 254. |
| `glab mr delete` | Not advertised | Yes | none | Missing agent review lifecycle, discovery or comment-management operation. Gap issue 254. |
| `glab mr diff` | Similar: `gh pr diff` | Yes | partial | R reviews.files includes revision-bound paginated patches; no complete raw diff/patch download. Gap issue 254. |
| `glab mr for` | Not advertised | Yes | none | Missing agent review lifecycle, discovery or comment-management operation. Gap issue 254. |
| `glab mr issues` | Not advertised | Yes | partial | R issues.relations reviews gives issue-to-review links; no review-to-all-closing-issues query. Gap issue 254. |
| `glab mr list` | Similar: `gh pr list` | Yes | none | Missing agent review lifecycle, discovery or comment-management operation. Gap issue 254. |
| `glab mr merge` | Similar: `gh pr merge` | Yes | partial | W merge or enqueue with captured native protections; CE evidence can fail, tracked in issue 249. Not all CLI merge options. Gap issue 254. |
| `glab mr note` | Not advertised | Yes | partial | Command group; individual subcommands below. R existing threads and W replies/resolution; cannot create arbitrary new top-level notes or manage drafts. Gap issue 254. |
| `glab mr note create` | Not advertised | Yes | none | Missing agent review lifecycle, discovery or comment-management operation. Gap issue 254. |
| `glab mr note delete` | Not advertised | Yes | none | Missing agent review lifecycle, discovery or comment-management operation. Gap issue 254. |
| `glab mr note draft` | Not advertised | Yes | none | Command group; individual subcommands below. Missing agent review lifecycle, discovery or comment-management operation. Gap issue 254. |
| `glab mr note draft create` | Not advertised | Yes | none | Missing agent review lifecycle, discovery or comment-management operation. Gap issue 254. |
| `glab mr note draft delete` | Not advertised | Yes | none | Missing agent review lifecycle, discovery or comment-management operation. Gap issue 254. |
| `glab mr note draft list` | Not advertised | Yes | none | Missing agent review lifecycle, discovery or comment-management operation. Gap issue 254. |
| `glab mr note draft publish` | Not advertised | Yes | none | Missing agent review lifecycle, discovery or comment-management operation. Gap issue 254. |
| `glab mr note draft update` | Not advertised | Yes | none | Missing agent review lifecycle, discovery or comment-management operation. Gap issue 254. |
| `glab mr note list` | Not advertised | Yes | partial | R reviews.threads with revision/cursor; no draft or full note-management equivalent. Gap issue 254. |
| `glab mr note reopen` | Not advertised | Yes | partial | W review.set_resolved resolved=false for an observed thread. Review updated_at precondition correctness gap issue 248. |
| `glab mr note resolve` | Not advertised | Yes | partial | W review.set_resolved resolved=true for an observed thread. Review updated_at precondition correctness gap issue 248. |
| `glab mr note update` | Not advertised | Yes | none | Missing agent review lifecycle, discovery or comment-management operation. Gap issue 254. |
| `glab mr rebase` | Not advertised | Yes | none | Missing agent review lifecycle, discovery or comment-management operation. Gap issue 254. |
| `glab mr reopen` | Similar: `gh pr reopen` | Yes | none | Missing agent review lifecycle, discovery or comment-management operation. Gap issue 254. |
| `glab mr revoke` | Not advertised | Yes | partial | W review.gitlab_approval approve=false. Review updated_at precondition correctness gap issue 248. |
| `glab mr subscribe` | Not advertised | Yes | none | Missing agent review lifecycle, discovery or comment-management operation. Gap issue 254. |
| `glab mr todo` | Not advertised | Yes | none | Missing agent review lifecycle, discovery or comment-management operation. Gap issue 254. |
| `glab mr unsubscribe` | Not advertised | Yes | none | Missing agent review lifecycle, discovery or comment-management operation. Gap issue 254. |
| `glab mr update` | Not advertised | Yes | partial | W review.update/set_draft/set_reviewers; missing lifecycle, assignment and merge-option fields. Gap issue 254. |
| `glab mr view` | Similar: `gh pr view` | Yes | partial | R review.resolve_review, reviews.detail/threads and ci; not all CLI fields. Gap issue 254. |

#### glab opentofu

| Command | GitHub support | GitLab support | Noli coverage | Notes |
| --- | --- | --- | --- | --- |
| `glab opentofu` | Not advertised | Yes | none | Command group; individual subcommands below. No Codespaces, Kubernetes-agent or OpenTofu state resource intent. Gap [#112](https://github.com/MelonSmasher/noli/issues/112). |
| `glab opentofu init` | Not advertised | Yes | none | No Codespaces, Kubernetes-agent or OpenTofu state resource intent. Gap [#112](https://github.com/MelonSmasher/noli/issues/112). |
| `glab opentofu state` | Not advertised | Yes | none | Command group; individual subcommands below. No Codespaces, Kubernetes-agent or OpenTofu state resource intent. Gap [#112](https://github.com/MelonSmasher/noli/issues/112). |
| `glab opentofu state delete` | Not advertised | Yes | none | No Codespaces, Kubernetes-agent or OpenTofu state resource intent. Gap [#112](https://github.com/MelonSmasher/noli/issues/112). |
| `glab opentofu state download` | Not advertised | Yes | none | No Codespaces, Kubernetes-agent or OpenTofu state resource intent. Gap [#112](https://github.com/MelonSmasher/noli/issues/112). |
| `glab opentofu state list` | Not advertised | Yes | none | No Codespaces, Kubernetes-agent or OpenTofu state resource intent. Gap [#112](https://github.com/MelonSmasher/noli/issues/112). |
| `glab opentofu state lock` | Not advertised | Yes | none | No Codespaces, Kubernetes-agent or OpenTofu state resource intent. Gap [#112](https://github.com/MelonSmasher/noli/issues/112). |
| `glab opentofu state unlock` | Not advertised | Yes | none | No Codespaces, Kubernetes-agent or OpenTofu state resource intent. Gap [#112](https://github.com/MelonSmasher/noli/issues/112). |

#### glab orbit

| Command | GitHub support | GitLab support | Noli coverage | Notes |
| --- | --- | --- | --- | --- |
| `glab orbit` | Not advertised | Yes | none | Command group; individual subcommands below. Excluded local CLI configuration, launcher, cache, trust-root or output helper; no forge issue. |
| `glab orbit update` | Not advertised | Yes | none | Excluded local CLI configuration, launcher, cache, trust-root or output helper; no forge issue. |

#### glab packages

| Command | GitHub support | GitLab support | Noli coverage | Notes |
| --- | --- | --- | --- | --- |
| `glab packages` | Not advertised | Yes | partial | Command group; individual subcommands below. No exposed native request for this distribution or verification capability. Gap issue 258. |
| `glab packages delete` | Not advertised | Yes | none | No exposed native request for this distribution or verification capability. Gap issue 258. |
| `glab packages download` | Not advertised | Yes | none | No exposed native request for this distribution or verification capability. Gap issue 258. |
| `glab packages list` | Not advertised | Yes | none | No exposed native request for this distribution or verification capability. Gap issue 258. |
| `glab packages upload` | Not advertised | Yes | partial | W release.gitlab_package_upload supports release-bound generic package uploads, not general package registry management. Gap issue 258. |

#### glab release

| Command | GitHub support | GitLab support | Noli coverage | Notes |
| --- | --- | --- | --- | --- |
| `glab release` | Similar: `gh release` | Yes | partial | Command group; individual subcommands below. No exposed native request for this distribution or verification capability. Gap issue 258. |
| `glab release create` | Similar: `gh release create` | Yes | partial | W release.create supports pinned tag/SHA, name/body; no milestone/released-at fields or arbitrary release links. Gap issue 258. |
| `glab release delete` | Similar: `gh release delete` | Yes | partial | W release.delete_release and separate delete_tag approvals; CLI combined cleanup requires separate writes. Gap issue 258. |
| `glab release download` | Similar: `gh release download` | Yes | partial | Native releases.download exists and R release_files lists selections; no agent download intent. Gap issue 258. |
| `glab release list` | Similar: `gh release list` | Yes | full | R releases.list with native pagination. |
| `glab release upload` | Similar: `gh release upload` | Yes | partial | W gitlab_package_upload and gitlab_release_link cover captured generic-package assets only, not arbitrary upload/link forms. Gap issue 258. |
| `glab release view` | Similar: `gh release view` | Yes | full | R releases.detail and assets. |

#### glab repo

| Command | GitHub support | GitLab support | Noli coverage | Notes |
| --- | --- | --- | --- | --- |
| `glab repo` | Similar: `gh repo` | Yes | partial | Command group; individual subcommands below. No agent repository discovery/content/search/admin request. Gap issue 252. |
| `glab repo archive` | Similar: `gh repo archive` | Yes | none | No agent repository discovery/content/search/admin request. Gap issue 252. |
| `glab repo clone` | Similar: `gh repo clone` | Yes | none | Excluded local CLI/UI/Git helper. No separate forge gap; remote prerequisites map to issue 252. |
| `glab repo contributors` | Not advertised | Yes | none | No agent repository discovery/content/search/admin request. Gap issue 252. |
| `glab repo create` | Similar: `gh repo create` | Yes | none | No agent repository discovery/content/search/admin request. Gap issue 252. |
| `glab repo delete` | Similar: `gh repo delete` | Yes | none | No agent repository discovery/content/search/admin request. Gap issue 252. |
| `glab repo fork` | Similar: `gh repo fork` | Yes | none | No agent repository discovery/content/search/admin request. Gap issue 252. |
| `glab repo list` | Similar: `gh repo list` | Yes | none | No agent repository discovery/content/search/admin request. Gap issue 252. |
| `glab repo members` | Not advertised | Yes | none | Command group; individual subcommands below. No agent repository discovery/content/search/admin request. Gap issue 252. |
| `glab repo members add` | Not advertised | Yes | none | No agent repository discovery/content/search/admin request. Gap issue 252. |
| `glab repo members remove` | Not advertised | Yes | none | No agent repository discovery/content/search/admin request. Gap issue 252. |
| `glab repo mirror` | Not advertised | Yes | none | No agent repository discovery/content/search/admin request. Gap issue 252. |
| `glab repo prune` | Not advertised | Yes | none | Excluded local CLI/UI/Git helper. No separate forge gap; remote prerequisites map to issue 252. |
| `glab repo publish` | Not advertised | Yes | none | Command group; individual subcommands below. No agent repository discovery/content/search/admin request. Gap issue 252. |
| `glab repo publish catalog` | Not advertised | Yes | none | No agent repository discovery/content/search/admin request. Gap issue 252. |
| `glab repo remote` | Not advertised | Yes | none | Command group; individual subcommands below. Excluded local CLI/UI/Git helper. No separate forge gap; remote prerequisites map to issue 252. |
| `glab repo remote add` | Not advertised | Yes | none | Excluded local CLI/UI/Git helper. No separate forge gap; remote prerequisites map to issue 252. |
| `glab repo search` | Not advertised | Yes | none | No agent repository discovery/content/search/admin request. Gap issue 252. |
| `glab repo transfer` | Not advertised | Yes | none | No agent repository discovery/content/search/admin request. Gap issue 252. |
| `glab repo update` | Not advertised | Yes | none | No agent repository discovery/content/search/admin request. Gap issue 252. |
| `glab repo view` | Similar: `gh repo view` | Yes | partial | R review.read accepts a repository handle and returns typed repository metadata; no README/content view. Gap issue 252. |

#### glab runner

| Command | GitHub support | GitLab support | Noli coverage | Notes |
| --- | --- | --- | --- | --- |
| `glab runner` | Not advertised | Yes | none | Command group; individual subcommands below. No runner/controller read or write intent. Gap [#109](https://github.com/MelonSmasher/noli/issues/109). |
| `glab runner assign` | Not advertised | Yes | none | No runner/controller read or write intent. Gap [#109](https://github.com/MelonSmasher/noli/issues/109). |
| `glab runner delete` | Not advertised | Yes | none | No runner/controller read or write intent. Gap [#109](https://github.com/MelonSmasher/noli/issues/109). |
| `glab runner jobs` | Not advertised | Yes | none | No runner/controller read or write intent. Gap [#109](https://github.com/MelonSmasher/noli/issues/109). |
| `glab runner list` | Not advertised | Yes | none | No runner/controller read or write intent. Gap [#109](https://github.com/MelonSmasher/noli/issues/109). |
| `glab runner managers` | Not advertised | Yes | none | No runner/controller read or write intent. Gap [#109](https://github.com/MelonSmasher/noli/issues/109). |
| `glab runner unassign` | Not advertised | Yes | none | No runner/controller read or write intent. Gap [#109](https://github.com/MelonSmasher/noli/issues/109). |
| `glab runner update` | Not advertised | Yes | none | No runner/controller read or write intent. Gap [#109](https://github.com/MelonSmasher/noli/issues/109). |

#### glab runner-controller

| Command | GitHub support | GitLab support | Noli coverage | Notes |
| --- | --- | --- | --- | --- |
| `glab runner-controller` | Not advertised | Yes | none | Command group; individual subcommands below. No runner/controller read or write intent. Gap [#109](https://github.com/MelonSmasher/noli/issues/109). |
| `glab runner-controller create` | Not advertised | Yes | none | No runner/controller read or write intent. Gap [#109](https://github.com/MelonSmasher/noli/issues/109). |
| `glab runner-controller delete` | Not advertised | Yes | none | No runner/controller read or write intent. Gap [#109](https://github.com/MelonSmasher/noli/issues/109). |
| `glab runner-controller get` | Not advertised | Yes | none | No runner/controller read or write intent. Gap [#109](https://github.com/MelonSmasher/noli/issues/109). |
| `glab runner-controller list` | Not advertised | Yes | none | No runner/controller read or write intent. Gap [#109](https://github.com/MelonSmasher/noli/issues/109). |
| `glab runner-controller scope` | Not advertised | Yes | none | Command group; individual subcommands below. No runner/controller read or write intent. Gap [#109](https://github.com/MelonSmasher/noli/issues/109). |
| `glab runner-controller scope create` | Not advertised | Yes | none | No runner/controller read or write intent. Gap [#109](https://github.com/MelonSmasher/noli/issues/109). |
| `glab runner-controller scope delete` | Not advertised | Yes | none | No runner/controller read or write intent. Gap [#109](https://github.com/MelonSmasher/noli/issues/109). |
| `glab runner-controller scope list` | Not advertised | Yes | none | No runner/controller read or write intent. Gap [#109](https://github.com/MelonSmasher/noli/issues/109). |
| `glab runner-controller token` | Not advertised | Yes | none | Command group; individual subcommands below. No runner/controller read or write intent. Gap [#109](https://github.com/MelonSmasher/noli/issues/109). |
| `glab runner-controller token create` | Not advertised | Yes | none | No runner/controller read or write intent. Gap [#109](https://github.com/MelonSmasher/noli/issues/109). |
| `glab runner-controller token list` | Not advertised | Yes | none | No runner/controller read or write intent. Gap [#109](https://github.com/MelonSmasher/noli/issues/109). |
| `glab runner-controller token revoke` | Not advertised | Yes | none | No runner/controller read or write intent. Gap [#109](https://github.com/MelonSmasher/noli/issues/109). |
| `glab runner-controller token rotate` | Not advertised | Yes | none | No runner/controller read or write intent. Gap [#109](https://github.com/MelonSmasher/noli/issues/109). |
| `glab runner-controller update` | Not advertised | Yes | none | No runner/controller read or write intent. Gap [#109](https://github.com/MelonSmasher/noli/issues/109). |

#### glab schedule

| Command | GitHub support | GitLab support | Noli coverage | Notes |
| --- | --- | --- | --- | --- |
| `glab schedule` | Not advertised | Yes | partial | Native list/detail/associated pipelines and play; management remains [#109](https://github.com/MelonSmasher/noli/issues/109). |
| `glab schedule create` | Not advertised | Yes | none | Schedule creation remains [#109](https://github.com/MelonSmasher/noli/issues/109). |
| `glab schedule delete` | Not advertised | Yes | none | Schedule deletion remains [#109](https://github.com/MelonSmasher/noli/issues/109). |
| `glab schedule list` | Not advertised | Yes | native | Bounded `ci_actions` schedule list/detail/associated-pipeline reads; variable/input values redacted, incomplete configuration explicit. |
| `glab schedule run` | Not advertised | Yes | native | Exact-operation `play_schedule` with keyed configuration fencing. Native 201 acknowledges asynchronous play without a pipeline ID; no guessed attribution or replay. Exact observed pipelines support native watching. issue 364. |
| `glab schedule update` | Not advertised | Yes | none | Schedule updates remain [#109](https://github.com/MelonSmasher/noli/issues/109). |

#### glab search

| Command | GitHub support | GitLab support | Noli coverage | Notes |
| --- | --- | --- | --- | --- |
| `glab search` | Not advertised | Yes | none | Command group; individual subcommands below. No agent repository discovery/content/search/admin request. Gap issue 252. |
| `glab search semantic` | Not advertised | Yes | none | No agent repository discovery/content/search/admin request. Gap issue 252. |

#### glab securefile

| Command | GitHub support | GitLab support | Noli coverage | Notes |
| --- | --- | --- | --- | --- |
| `glab securefile` | Not advertised | Yes | none | Command group; individual subcommands below. No exposed native request for this distribution or verification capability. Gap issue 258. |
| `glab securefile create` | Not advertised | Yes | none | No exposed native request for this distribution or verification capability. Gap issue 258. |
| `glab securefile download` | Not advertised | Yes | none | No exposed native request for this distribution or verification capability. Gap issue 258. |
| `glab securefile get` | Not advertised | Yes | none | No exposed native request for this distribution or verification capability. Gap issue 258. |
| `glab securefile list` | Not advertised | Yes | none | No exposed native request for this distribution or verification capability. Gap issue 258. |
| `glab securefile remove` | Not advertised | Yes | none | No exposed native request for this distribution or verification capability. Gap issue 258. |
| `glab securefile update` | Not advertised | Yes | none | No exposed native request for this distribution or verification capability. Gap issue 258. |

#### glab security

| Command | GitHub support | GitLab support | Noli coverage | Notes |
| --- | --- | --- | --- | --- |
| `glab security` | Not advertised | Yes | none | Command group; individual subcommands below. No typed security-profile or package-firewall request. Gap [#113](https://github.com/MelonSmasher/noli/issues/113). |
| `glab security config` | Not advertised | Yes | none | Command group; individual subcommands below. No typed security-profile or package-firewall request. Gap [#113](https://github.com/MelonSmasher/noli/issues/113). |
| `glab security config disable` | Not advertised | Yes | none | No typed security-profile or package-firewall request. Gap [#113](https://github.com/MelonSmasher/noli/issues/113). |
| `glab security config enable` | Not advertised | Yes | none | No typed security-profile or package-firewall request. Gap [#113](https://github.com/MelonSmasher/noli/issues/113). |
| `glab security config status` | Not advertised | Yes | none | No typed security-profile or package-firewall request. Gap [#113](https://github.com/MelonSmasher/noli/issues/113). |

#### glab skills

| Command | GitHub support | GitLab support | Noli coverage | Notes |
| --- | --- | --- | --- | --- |
| `glab skills` | Not advertised | Yes | none | Command group; individual subcommands below. Excluded local CLI configuration, launcher, cache, trust-root or output helper; no forge issue. |
| `glab skills get` | Not advertised | Yes | none | Excluded local CLI configuration, launcher, cache, trust-root or output helper; no forge issue. |
| `glab skills install` | Not advertised | Yes | none | Excluded local CLI configuration, launcher, cache, trust-root or output helper; no forge issue. |
| `glab skills list` | Not advertised | Yes | none | Excluded local CLI configuration, launcher, cache, trust-root or output helper; no forge issue. |
| `glab skills update` | Not advertised | Yes | none | Excluded local CLI configuration, launcher, cache, trust-root or output helper; no forge issue. |

#### glab snippet

| Command | GitHub support | GitLab support | Noli coverage | Notes |
| --- | --- | --- | --- | --- |
| `glab snippet` | Not advertised | Yes | none | Command group; individual subcommands below. No discussion/gist/snippet/todo/activity resource intent. Gap [#110](https://github.com/MelonSmasher/noli/issues/110). |
| `glab snippet create` | Not advertised | Yes | none | No discussion/gist/snippet/todo/activity resource intent. Gap [#110](https://github.com/MelonSmasher/noli/issues/110). |

#### glab ssh-key

| Command | GitHub support | GitLab support | Noli coverage | Notes |
| --- | --- | --- | --- | --- |
| `glab ssh-key` | Similar: `gh ssh-key` | Yes | none | Command group; individual subcommands below. No typed key or access-token lifecycle intent. Gap [#111](https://github.com/MelonSmasher/noli/issues/111). |
| `glab ssh-key add` | Similar: `gh ssh-key add` | Yes | none | No typed key or access-token lifecycle intent. Gap [#111](https://github.com/MelonSmasher/noli/issues/111). |
| `glab ssh-key delete` | Similar: `gh ssh-key delete` | Yes | none | No typed key or access-token lifecycle intent. Gap [#111](https://github.com/MelonSmasher/noli/issues/111). |
| `glab ssh-key get` | Not advertised | Yes | none | No typed key or access-token lifecycle intent. Gap [#111](https://github.com/MelonSmasher/noli/issues/111). |
| `glab ssh-key list` | Similar: `gh ssh-key list` | Yes | none | No typed key or access-token lifecycle intent. Gap [#111](https://github.com/MelonSmasher/noli/issues/111). |

#### glab stack

| Command | GitHub support | GitLab support | Noli coverage | Notes |
| --- | --- | --- | --- | --- |
| `glab stack` | Not advertised | Yes | partial | Command group; individual subcommands below. Excluded local CLI/UI/Git helper. No separate forge gap; remote prerequisites map to issue 254. |
| `glab stack amend` | Not advertised | Yes | none | Excluded local CLI/UI/Git helper. No separate forge gap; remote prerequisites map to issue 254. |
| `glab stack create` | Not advertised | Yes | none | Excluded local CLI/UI/Git helper. No separate forge gap; remote prerequisites map to issue 254. |
| `glab stack delete` | Not advertised | Yes | none | Excluded local CLI/UI/Git helper. No separate forge gap; remote prerequisites map to issue 254. |
| `glab stack first` | Not advertised | Yes | none | Excluded local CLI/UI/Git helper. No separate forge gap; remote prerequisites map to issue 254. |
| `glab stack infer` | Not advertised | Yes | none | Excluded local CLI/UI/Git helper. No separate forge gap; remote prerequisites map to issue 254. |
| `glab stack last` | Not advertised | Yes | none | Excluded local CLI/UI/Git helper. No separate forge gap; remote prerequisites map to issue 254. |
| `glab stack list` | Not advertised | Yes | none | Excluded local CLI/UI/Git helper. No separate forge gap; remote prerequisites map to issue 254. |
| `glab stack move` | Not advertised | Yes | none | Excluded local CLI/UI/Git helper. No separate forge gap; remote prerequisites map to issue 254. |
| `glab stack next` | Not advertised | Yes | none | Excluded local CLI/UI/Git helper. No separate forge gap; remote prerequisites map to issue 254. |
| `glab stack prev` | Not advertised | Yes | none | Excluded local CLI/UI/Git helper. No separate forge gap; remote prerequisites map to issue 254. |
| `glab stack reorder` | Not advertised | Yes | none | Excluded local CLI/UI/Git helper. No separate forge gap; remote prerequisites map to issue 254. |
| `glab stack save` | Not advertised | Yes | none | Excluded local CLI/UI/Git helper. No separate forge gap; remote prerequisites map to issue 254. |
| `glab stack switch` | Not advertised | Yes | none | Excluded local CLI/UI/Git helper. No separate forge gap; remote prerequisites map to issue 254. |
| `glab stack sync` | Not advertised | Yes | partial | W create_review can create individual stacked MRs; stack Git orchestration is local and remote branch/assignment controls are incomplete. Gap issue 254. |

#### glab todo

| Command | GitHub support | GitLab support | Noli coverage | Notes |
| --- | --- | --- | --- | --- |
| `glab todo` | Not advertised | Yes | none | Command group; individual subcommands below. No discussion/gist/snippet/todo/activity resource intent. Gap [#110](https://github.com/MelonSmasher/noli/issues/110). |
| `glab todo done` | Not advertised | Yes | none | No discussion/gist/snippet/todo/activity resource intent. Gap [#110](https://github.com/MelonSmasher/noli/issues/110). |
| `glab todo list` | Not advertised | Yes | none | No discussion/gist/snippet/todo/activity resource intent. Gap [#110](https://github.com/MelonSmasher/noli/issues/110). |

#### glab token

| Command | GitHub support | GitLab support | Noli coverage | Notes |
| --- | --- | --- | --- | --- |
| `glab token` | Not advertised | Yes | none | Command group; individual subcommands below. No typed key or access-token lifecycle intent. Gap [#111](https://github.com/MelonSmasher/noli/issues/111). |
| `glab token create` | Not advertised | Yes | none | No typed key or access-token lifecycle intent. Gap [#111](https://github.com/MelonSmasher/noli/issues/111). |
| `glab token list` | Not advertised | Yes | none | No typed key or access-token lifecycle intent. Gap [#111](https://github.com/MelonSmasher/noli/issues/111). |
| `glab token revoke` | Not advertised | Yes | none | No typed key or access-token lifecycle intent. Gap [#111](https://github.com/MelonSmasher/noli/issues/111). |
| `glab token rotate` | Not advertised | Yes | none | No typed key or access-token lifecycle intent. Gap [#111](https://github.com/MelonSmasher/noli/issues/111). |

#### glab user

| Command | GitHub support | GitLab support | Noli coverage | Notes |
| --- | --- | --- | --- | --- |
| `glab user` | Not advertised | Yes | none | Command group; individual subcommands below. No discussion/gist/snippet/todo/activity resource intent. Gap [#110](https://github.com/MelonSmasher/noli/issues/110). |
| `glab user events` | Not advertised | Yes | none | No discussion/gist/snippet/todo/activity resource intent. Gap [#110](https://github.com/MelonSmasher/noli/issues/110). |

#### glab variable

| Command | GitHub support | GitLab support | Noli coverage | Notes |
| --- | --- | --- | --- | --- |
| `glab variable` | Similar: `gh variable` | Yes | none | Command group; individual subcommands below. Absent at audit baseline. #250 part 1 owns metadata-only secret reads and private-selection writes at all requested scopes. issue 250. |
| `glab variable delete` | Similar: `gh variable delete` | Yes | none | Absent at audit baseline. #250 part 1 owns metadata-only secret reads and private-selection writes at all requested scopes. issue 250. |
| `glab variable export` | Not advertised | Yes | none | Absent at audit baseline. #250 part 1 owns metadata-only secret reads and private-selection writes at all requested scopes. issue 250. |
| `glab variable get` | Similar: `gh variable get` | Yes | none | Absent at audit baseline. #250 part 1 owns metadata-only secret reads and private-selection writes at all requested scopes. issue 250. |
| `glab variable import` | Not advertised | Yes | none | Absent at audit baseline. #250 part 1 owns metadata-only secret reads and private-selection writes at all requested scopes. issue 250. |
| `glab variable list` | Similar: `gh variable list` | Yes | none | Absent at audit baseline. #250 part 1 owns metadata-only secret reads and private-selection writes at all requested scopes. issue 250. |
| `glab variable set` | Similar: `gh variable set` | Yes | none | Absent at audit baseline. #250 part 1 owns metadata-only secret reads and private-selection writes at all requested scopes. issue 250. |
| `glab variable update` | Not advertised | Yes | none | Absent at audit baseline. #250 part 1 owns metadata-only secret reads and private-selection writes at all requested scopes. issue 250. |

#### glab version

| Command | GitHub support | GitLab support | Noli coverage | Notes |
| --- | --- | --- | --- | --- |
| `glab version` | Not advertised | Yes | none | Excluded local CLI configuration, launcher, cache, trust-root or output helper; no forge issue. |

#### glab whatsnew

| Command | GitHub support | GitLab support | Noli coverage | Notes |
| --- | --- | --- | --- | --- |
| `glab whatsnew` | Not advertised | Yes | none | Excluded local CLI configuration, launcher, cache, trust-root or output helper; no forge issue. |

#### glab work-items

| Command | GitHub support | GitLab support | Noli coverage | Notes |
| --- | --- | --- | --- | --- |
| `glab work-items` | Not advertised | Yes | partial | Generic issue reads cover issue-backed work items, not typed project/group work-item lifecycle or widgets. Gap issue 253. |
| `glab work-items create` | Not advertised | Yes | none | Missing typed lifecycle or type-specific issue operation. Gap issue 253. |
| `glab work-items delete` | Not advertised | Yes | none | Missing typed lifecycle or type-specific issue operation. Gap issue 253. |
| `glab work-items list` | Not advertised | Yes | partial | R issues.list exposes an issue_type subset, not unified typed work-item or group queries. Gap issue 253. |
| `glab work-items update` | Not advertised | Yes | none | Missing typed lifecycle or type-specific issue operation. Gap issue 253. |

## Advertised aliases

These aliases inherit coverage from their canonical command. The root `gh co` alias also appears in the inventory because it is installed separately. The CLI help describes GitLab `pipe` and `pipeline` as deprecated aliases for `ci`.

| Canonical command | Aliases in installed help |
| --- | --- |
| `gh agent-task` | `gh agent-tasks`, `gh agent`, `gh agents` |
| `gh alias list` | `gh alias ls` |
| `gh attestation` | `gh at` |
| `gh cache list` | `gh cache ls` |
| `gh codespace` | `gh cs` |
| `gh codespace list` | `gh codespace ls`, `gh cs ls` |
| `gh config list` | `gh config ls` |
| `gh discussion list` | `gh discussion ls` |
| `gh extension` | `gh extensions`, `gh ext` |
| `gh extension list` | `gh ext ls`, `gh extension ls`, `gh extensions ls` |
| `gh extension remove` | `gh ext uninstall`, `gh extension uninstall`, `gh extensions uninstall` |
| `gh gist create` | `gh gist new` |
| `gh gist list` | `gh gist ls` |
| `gh gpg-key list` | `gh gpg-key ls` |
| `gh issue create` | `gh issue new` |
| `gh issue list` | `gh issue ls` |
| `gh label list` | `gh label ls` |
| `gh org list` | `gh org ls` |
| `gh pr checkout` | `gh pr co` |
| `gh pr create` | `gh pr new` |
| `gh pr list` | `gh pr ls` |
| `gh project list` | `gh project ls` |
| `gh release create` | `gh release new` |
| `gh release list` | `gh release ls` |
| `gh repo autolink create` | `gh repo autolink new` |
| `gh repo autolink list` | `gh repo autolink ls` |
| `gh repo create` | `gh repo new` |
| `gh repo deploy-key list` | `gh repo deploy-key ls` |
| `gh repo gitignore list` | `gh repo gitignore ls` |
| `gh repo license list` | `gh repo license ls` |
| `gh repo list` | `gh repo ls` |
| `gh ruleset` | `gh rs` |
| `gh ruleset list` | `gh rs ls`, `gh ruleset ls` |
| `gh run list` | `gh run ls` |
| `gh secret delete` | `gh secret remove` |
| `gh secret list` | `gh secret ls` |
| `gh skill` | `gh skills` |
| `gh skill install` | `gh skill add`, `gh skills add` |
| `gh skill list` | `gh skill ls`, `gh skills ls` |
| `gh skill preview` | `gh skill show`, `gh skills show` |
| `gh ssh-key list` | `gh ssh-key ls` |
| `gh variable delete` | `gh variable remove` |
| `gh variable list` | `gh variable ls` |
| `gh workflow list` | `gh workflow ls` |

## Maintenance

When closing a gap, update the relevant rows against the shipped agent tool schema and provider dispatch, not just new UI types. Keep partial coverage when an implementation exists but agents cannot reach it. Re-run the help inventory when upgrading either CLI; preview commands and their nesting can change between releases. Keep #248 and #249 linked until their correctness fixes are qualified.
