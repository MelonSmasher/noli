# Noli

Noli is a GUI for coding agents across a fleet of the owner's own machines. A Node WebSocket server wraps three managed harnesses (Claude Code, Codex and Antigravity) and serves web and desktop clients. Paired machines reach each other only through Noli Mesh. The upstream credit lives in `LICENSE`, `NOTICE` and `README.md` and nowhere else.

The port of Noli's features onto this codebase follows [the port plan](.noli-prototype/PORT-PLAN.md). Where it records a decision or an assumption, follow it.

## What Noli does not compromise on

1. **Performance.** Follow [Noli's rules](#noli-rules) below. Too much data over WebSockets, timers or animations that keep running on hidden surfaces, unbounded lists and polling are the usual regressions.
2. **Keep work moving.** A provider running out moves the turn to the next account or model with a quiet notice; it never ends in an error and a halt.
3. **Remote over Mesh.** Every feature works for a thread on a paired machine, reached through Noli Mesh. There is no other remote route.
4. **Two surfaces.** **Desktop** (Electron, bundles the server) and **web** (served by the `noli` command). Mobile is built outside this repository.
5. **Noli identity only.** No Noli name, mark, identifier, path or host in the product. `scripts/rebrand.ts` keeps upstream releases renamed.

Do not preserve complexity just because it already exists. Do not introduce machinery because it looks architecturally impressive. Understand the real constraint, then fight for the smallest model that makes the correct behavior unsurprising. Channel both "measure twice, cut once" and "yagni".

Contributions often come from Noli itself, controlled remotely. Be careful about accessing data, killing dev servers, and other things that may damage the Noli instance the contributor is using.

## Terminology

- **you** = the agent reading this file. **owner** = the person building and running Noli. **user** = person driving coding agents in Noli. **agent** = coding agent running inside Noli.
- Domain terms (environment, project, thread, turn, provider, checkpoint, etc.): [00_glossary.md](docs/internals/00_glossary.md).

## The three ways to hurt yourself

1. **Killing by pattern.** Never `pkill -f`, `pgrep | kill`, or `kill` a PID you found by matching a name, path, or worktree string. Your own agent process has this worktree's path in its argv, and this machine runs several other dev servers at once. Kill only a PID you captured at spawn, or the owner of your port from `ss -H -ltnp` after confirming `/proc/<pid>/cwd` is your worktree.
2. **Writing to the live install.** The installed Noli keeps its data in `~/.noli` and in `codes.noli` directories, in use while you work; `~/.noli` is also this checkout's default home. Never start a server against them, never open them read-write, never clean them up. Every development run names its own `--base-dir` and sources `.noli-prototype/env.sh`.
3. **Baking in origins.** Never set `VITE_HTTP_URL` or `VITE_WS_URL` for dev. Dev is single-origin and Vite proxies `/api`, `/ws`, `/oauth`, and `/.well-known`. Setting them bakes localhost into the bundle and silently breaks every remote browser.

## Hit every surface

The most common defect in this repo is a change that works on the path you tested and is missing everywhere else. Before calling frontend work done, walk this list and say which entries applied:

- **Entry points.** Chat view, Settings, command palette, and keybindings. Fixing one is not fixing the feature.
- **Clients.** Web and desktop (Electron shell/IPC). Shared logic lives in `packages/client-runtime`, which the mobile app outside this repository also uses.
- **Providers.** Every provider adapter needs a decision, even if the decision is "not supported here".
- **Agents.** Capabilities a user triggers should be service methods reachable by MCP tools and scheduled tasks, not inline handler code.
- **Contracts.** Wire changes go in `packages/contracts` so server, web and desktop follow.
- **Reverse states.** Every way in needs a way out and a way to see it (snooze/unsnooze, close/reopen). A one-way door is a bug.
- **Connection modes.** Local and Noli Mesh; multi-device and multi-environment.
- **Languages.** Translate user-facing copy in `apps/web/src/i18n/translations` (`vp run i18n:generate` / `vp run i18n:check`). See [14_i18n.md](docs/internals/14_i18n.md).
- **Docs.** Check whether the change makes existing guidance inaccurate. Follow [Documentation](#documentation).

## Dev servers and test data

See [00_development.md](docs/operations/00_development.md) for setup, ports, seeding (`vp run migrate-dev-db`), and [reusable dev auth](docs/operations/00_development.md#reusable-dev-credential). Agent-specific rules:

- **Worktree setup:** Wait while `.noli/setup-running` names a live PID; do not run `vp i` concurrently. If no `.noli/setup-*` marker exists, run `vp i` yourself.
- **Process lifecycle:** Start dev servers and builds from your own shell so they exit with your session—never detach with `systemd-run`, `nohup`, `setsid`, or `tmux` unless asked. Stop background tasks with your harness's own stop (`vp` does not forward SIGTERM to child Vite/server processes).
- **Test data:** Always copy in (never symlink) and refresh `statev2.sqlite`, not `state.sqlite`. Bring `secrets` / `settings.json` only if the flow under test needs them.
- **Extra checkouts:** Put `git worktree add` next to this worktree, not in `/tmp`, and remove it when done.

## Verifying

- **Tests are written, not run, during feature work.** Put the test in the same commit as the change. Do not run test suites or single test files, yourself or in CI, until a promotion: the promotion from `staging` to `main` runs every suite in bulk on the whole train of commits. See section 18 of [the port plan](.noli-prototype/PORT-PLAN.md).
- Per change, run only what is nearly free: the staged-file formatter and linter, and `vp run check <paths>` on the files you touched (format, lint, type errors and the Effect rules in one pass). Plain `vp lint` and `vp check` fail with an unknown `effecttsgo` plugin: only this script loads the Effect build of Oxlint. **Do not run `vp run check:changed` or repo-wide checks** (`vp run check` without paths, `vp run -r test`): the promotion owns them. Run `node -e` snippets from the owning package (`effect` does not resolve from repo root).
- Do not stop to ask when the port plan records the decision or an assumption. Where it does not, take the simpler option, say so in the commit, and keep going.
- Proof of a fix is not automatically a permanent test: commit a new test only when it clears the keep bar in [15_testing.md](docs/internals/15_testing.md) (zero new tests is valid, and almost never add a new standalone test file for a single bug fix). Follow [15_testing.md](docs/internals/15_testing.md) for draining async work (no sleeps/polling), web browser tests (`await using screen = await render(...)`), and real-app [Scenarios](docs/internals/15_testing.md#scenarios) (`vp run scenarios:prove`).
- Give user-visible frontend changes one integrated pass in a real client with `test-noli-app` (primary agent only; subagents do not launch dev servers). Inspect the rendered result and walk the flow as a user using the feature—checking layout, visual hierarchy, and ergonomics—and fix anything rough until you are satisfied before handing back. Use the free `Replay (dev)` provider unless the change depends on a real provider (then pick its cheapest model, e.g. Haiku).

## Evals

`evals/` checks how real models behave with Noli's model-facing text: agent instructions, MCP tool descriptions and schemas, and generated titles. Before changing that text, read [evals/README.md](evals/README.md) and run the evals it names. When fixing a model behavior bug, add a case that fails before the fix.

## Pull requests

- Never make a PR unless the owner explicitly asks for one. Never push to `main` or `staging` of `MelonSmasher/noli`, never push a tag and never publish a release from this fork until the owner says so; branches carry the prefix `next/` (port plan, section 18.3).
- `origin` is this repository. Add no remote for upstream: `gh` and Noli's forge would take a remote named `upstream` as the default repository. The upstream sync fetches it by URL.
- Conventional commit titles, plain language: `fix(web): new threads no longer spike CPU`.
- Body: the problem in a sentence or two, then how you fixed it. Record any choice the port plan did not make. End with the model and harness that did the work.
- The repository is public: no hostnames, LAN addresses, tailnet names, home paths, tokens, captures or per-environment state in a commit. Scan before every push.
- UI changes need before/after images; motion or timing needs a short video. Upload PR evidence to GitHub—never commit PR-only screenshots or assets.
- One request is one PR. Split only when asked.

## Documentation

Most code changes do not need an internal documentation change. Agents can read the code.

- `docs/internals/` is for architectural decisions and their reasons, constraints that span components, and implementation traps that are hard to discover from the source. Before adding a paragraph, ask what a maintainer would get wrong without it. If reading the relevant code answers the question, leave it out.
- Do not document every feature, enumerate fields, methods, constants, timeouts, or migration numbers, narrate control flow, maintain file catalogs, or append PR summaries. Anything that can drift will drift; types, tests, and code already record the implementation. The glossary defines shared vocabulary; it is not a feature index.
- A local reason the code can't show goes in a short nearby code comment. Use an internal doc when the reasoning crosses boundaries or needs context the code cannot carry well. Link to the relevant source instead of copying it.
- When a documented decision or constraint changes, rewrite or remove the affected text. Do not append another account of the new behavior. A new internal page needs a distinct, durable reason to exist.
- `docs/operations/` holds maintainer setup, release, and debugging runbooks.

## Plans and work artifacts

- Do not commit implementation plans, research notes, or agent scratch files (keep temporary material outside the worktree).
- Track active maintainer work in its GitHub issue or project item; external proposals belong in Ideas discussions. A merged PR is the implementation record.

## Where code lives

- `apps/server` - WebSocket, event-sourced orchestration (`Orchestrator` → `EventSink` → `EffectWorker`), providers, checkpointing. Read [02_effect-services.md](docs/internals/02_effect-services.md) and `.repos/effect/LLMS.md`.
- `apps/web` - React/Vite UI. `apps/desktop` wraps it in Electron.
- `packages/contracts` - Effect/Schema wire contracts plus small derived helpers. No heavy runtime logic.
- `packages/shared` - shared runtime utils, subpath exports, no barrel.
- `packages/client-runtime` - client connection and domain state shared by web, desktop and the mobile app.
- `.repos/` - vendored read-only references. Never edit or import from them (`vpr sync:repos` updates them; if sparse-checked-out, read via `git show origin/main:.repos/<path>`).

### Internal docs by area

Read the matching doc before changing code in that area; code review enforces them.

| Area                                       | Read first                                                                                               |
| ------------------------------------------ | -------------------------------------------------------------------------------------------------------- |
| Architecture & orchestration               | [00_glossary.md](docs/internals/00_glossary.md), [01_architecture.md](docs/internals/01_architecture.md) |
| Server Effect services & errors            | [02_effect-services.md](docs/internals/02_effect-services.md)                                            |
| Providers & ACP                            | [03_providers.md](docs/internals/03_providers.md)                                                        |
| Auth, MCP, assets, security                | [04_environment-auth.md](docs/internals/04_environment-auth.md), [SECURITY.md](SECURITY.md)              |
| Remote routes, Mesh, peer links, previews  | [05_remote.md](docs/internals/05_remote.md)                                                              |
| Client connection & sync runtime           | [09_connection-runtime.md](docs/internals/09_connection-runtime.md)                                      |
| Web UI primitives, styles & React Compiler | [10_web-ui.md](docs/internals/10_web-ui.md)                                                              |
| Visual design: look, glyphs, type, motion  | [11_design-language.md](docs/internals/11_design-language.md) (supersedes upstream's look)               |
| Translations & UI copy                     | [14_i18n.md](docs/internals/14_i18n.md)                                                                  |
| Writing & reviewing tests                  | [15_testing.md](docs/internals/15_testing.md)                                                            |
| Wire budgets, server metrics & perf        | [16_performance-regressions.md](docs/internals/16_performance-regressions.md)                            |
| Repo & package scripts                     | [17_scripts.md](docs/internals/17_scripts.md)                                                            |

## Taste

- Complexity belongs at the adapter boundary. Orchestration stays pure, UI stays dumb.
- Client mutations use `createEnvironmentRpcCommand`, declare protected methods in `CLIENT_GUARDED_RPC_SCOPES`, and gate UI with `permissionAtom` (server stays authoritative). Keep raw RPC clients inside `rpc/`.
- Server features are Effect services using `Effect.fn("Service.operation")` with thin transport handlers; see [02_effect-services.md](docs/internals/02_effect-services.md).
- `apps/web/src/components/ui` exports own their look (`shadcn/no-restyle` enforces this); see [10_web-ui.md](docs/internals/10_web-ui.md).
- Inferred types over annotations. `any` is the enemy.
- Default to no comment. Write one only for a constraint, external quirk, or invariant the code can't show (1–4 lines max; `noli/no-low-value-comments` enforces this).
- React effects are only for synchronizing with external systems. Derive in render and act in handlers; any remaining effect states its reason via `// oxlint-disable-next-line noli/no-unreasoned-state-sync -- <why>`.
- Motion follows Noli, not upstream (owner, 2026-12-13): continuous animation is allowed when it is optimized the way Noli's is. Motion is CSS keyframes with no per-frame JavaScript (frame swaps such as the braille spinner step); it pauses on hidden or offscreen surfaces and holds a still frame under reduced motion; keyframe timings come from shared constants that a test pins.
- Noli's look is [11_design-language.md](docs/internals/11_design-language.md), which supersedes upstream's visual defaults; follow it for any visual change.
- Upstream's UI stays intact; Noli's style goes into it (owner, 2026-12-13). Restyle the elements upstream already shows (theme, icons, glyphs, logo, motion) in the places and states it shows them. Never add an element or change when something displays to match Noli, unless the owner asks for that feature.
- Security matters, but do not over-index on dev-mode or maintainer-only features. Read [SECURITY.md](SECURITY.md) before auditing or triaging reports.
- If a rule here fights the task in front of you, say so loudly and get a human sign-off before breaking it.

## Noli rules

Carried from Noli's `PERFORMANCE.md` and `AGENTS.md`. Break one only with a measured justification in the commit and a test or budget that stops the exception from spreading.

1. **Acknowledge acceptance, not completion.** A user command (send, steer, queue, settings, stop) replies once its intent is durably recorded and published. It never waits for a provider, a subprocess, the network, a cold start or another thread's work. Only cheap local validation fails synchronously; anything slower fails later on the thread, and the user's input stays recoverable. Stop preempts. A repeated command id returns the same result and never runs twice.
2. **The UI reacts immediately.** Render the result locally before the server answers, reconcile by id, and revert with a visible notice on failure. Never block an unrelated interaction behind another's acknowledgement. Preserve drafts.
3. **Never hold a lock across slow work** (subprocesses, network, fsync, another queue, model calls). Snapshot under the lock, release, do the work, re-check the revision, publish.
4. **Keep blocking work off the event loop.** No synchronous filesystem, database, large JSON or crypto work on the server's or the renderer's main thread. Starting a process never forks the server.
5. **Database access.** WAL; one writer; pure reads never take the writer; no ad-hoc connections. Recurring paths cost O(new or changed data): maintain projections in the same transaction as the write, index every hot `WHERE`/`ORDER BY`/`JOIN`, never sort large JSON payloads in SQL. No no-op writes. Batch. Every growing table has retention. Migrations are append-only and correct on populated databases.
6. **Background work is event-driven and idle at rest.** A timer exists only for time-based work. Idle means zero database jobs, subprocesses and network per tick. Coalesce bursts, bound fan-out, back off retries. Client polling only while the surface is visible.
7. **Fleet replication and Mesh.** Per-exchange cost is proportional to new operations. Receiving nothing writes nothing. Reuse connections. New message kinds and fields are capability-negotiated and never sent to a peer that did not advertise them.
8. **Client data flow.** No per-item RPC fan-out. Publish what changed, not the whole state again. Render mounted rows only; never re-render history for unrelated updates; hidden surfaces suspend timers. Keystrokes and live events cost the same however long the thread is. Never lay out, parse or highlight very large text at once.
9. **Keep the prompt cache.** Never rewrite what was already sent to a model: no reordered or re-serialized system prompts, tools or history, no per-request values inside the cached prefix. Changing the model drops the cache; never switch models implicitly in background features.
10. **Logs are bounded.** Every log file is size-bounded and rotated. No line per successful high-frequency request. Repeated warnings are rate-limited. Never log secrets or raw provider output.
11. **Prove it.** A change in these areas carries the test that would have caught its regression: acceptance before execution, no write and no scan on idle paths, incremental equals full recomputation, a concurrent read completes while slow work runs.

**Decisions follow upstream's flow.** The owner adopted upstream's approval flow (2026-12-12): approvals render where upstream puts them, including the pending-approval row in the timeline (`apps/web/src/components/chat/TimelinePendingApprovalRow.tsx`). Keep new decision prompts consistent with it rather than inventing a second place for them.

**Review checklist.**

- [ ] Does any reply path wait for a provider, git, network, a cold start or another queue?
- [ ] Does the UI show the result before the server answers, and revert on failure?
- [ ] Is any lock held across slow work, or any blocking call made on the event loop?
- [ ] Does each touched database keep one writer and indexed, O(change) hot paths, with conditional writes and retention?
- [ ] Is the loop event-driven, idle at rest, backed off on retry, and coalesced?
- [ ] Are new Mesh and fleet fields capability-gated, with connections reused?
- [ ] Does the change keep the cached prompt prefix intact?
- [ ] Is every log bounded?
- [ ] Is there a regression test or budget proving the above?
