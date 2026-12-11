# Noli on T3 Code: port plan

Written 2026-12-11. It plans the move of Noli's features onto the fork in this branch (`noli-t3-prototype`: T3 Code v0.1.15, commit `4a68c841`, with Noli Mesh as the only remote route). [REPORT.md](REPORT.md) describes what the prototype already does and what it left open.

## How to read this

- **Paths.** `noli:` is `MelonSmasher/noli` (0.1.0). `mesh-core:` is `MelonSmasher/noli-mesh-core`. `noli-mobile:` is `MelonSmasher/noli-mobile`. A path with no prefix is in this fork. `base:` means the file exists at `4a68c841` and the fork removed it; restore it with `git show 4a68c841:<path>`.
- **`[INFERENCE]`** marks a claim taken from reading around the code, not from reading or running the thing itself. Each one is a check to make before building on it.
- **Sizes.** S: one seam and a new file or two. M: a new service with UI and tests. L: a new subsystem. XL: several subsystems.
- **Line numbers** were read on 2026-12-11 and will drift.

## 1. The decisions this plan makes

Each is argued in the section named. Section 16 lists the ones that are yours to overrule before work starts.

1. **Routing moves from requests to turns** (section 2). Noli routes every model request through a gateway. T3 has no gateway: it runs each vendor's own agent. Accounts, fallback, effort, model choice and prewalk are therefore decided once per turn, in the orchestrator.
2. **Rewrite in TypeScript inside the T3 server. Do not embed the Rust gateway** (section 2).
3. **One account is one provider instance.** Credentials live in the server's secret store and are handed to the vendor CLI at launch, without its refresh token (section 6.1).
4. **Fleet replication is a new protocol in the fork.** It keeps Noli's design and does not interoperate with Noli 0.1.0 servers (section 5.5).
5. **Forge: keep T3's source-control packages, and make `gh` and `glab` managed tools** with private config directories and replicated credentials. Noli's forge crate and Tasks are not ported (section 7).
6. **Auto-update: restore T3's updater and point it at Noli's releases.** Noli has no app self-updater to port (section 8).
7. **Mobile: T3's `apps/mobile`, with the Mesh runtime module taken from noli-mobile** (section 10).
8. **Prewalk becomes a plan-then-implement handoff at a turn boundary** (section 6.6).
9. **Replay the prototype onto current upstream before anything else** (section 14).
10. **New code goes in new directories**, with thin seams in upstream files (section 14).

## 2. The structural difference

| | Noli 0.1.0 | This fork |
|---|---|---|
| Agent runtime | One: Oh My Pi (OMP), through the `omp-noli` bridge | Each vendor's own: Claude Agent SDK, Codex app-server, Antigravity, Cursor, OpenCode, Pi, ACP agents |
| Between agent and provider | Noli Gateway (87k lines of Rust): every request is routed | Nothing: the vendor agent talks to its vendor |
| Unit of routing | One model request | One turn (`run`) of one thread |
| Account | Gateway `AccountRecord`; the vault holds the token | Provider instance with its own home directory |
| Subscription access | Official Claude Code and Codex clients, run as inference workers | The same official clients, run as the agent |

What follows from this:

- A thread's turn runs on one account and one model. An account cannot be swapped in the middle of a turn. Noli can retry one failed request on another account; the fork retries the turn.
- Noli's request-level schedules (`TakeTurns`, `Fastest` by time to first token, `LowestCost`) lose most of their meaning. Section 6.1 keeps the ones that work per turn.
- Per-role routing inside one agent (`smol`, `slow`) does not exist: a vendor agent chooses its own helper models.
- The usage ledger cannot be built from requests. T3 reads usage from transcripts and from each vendor's usage windows.

**Why not run the Rust gateway as a sidecar.** It is possible: point Claude Code and Codex at a local gateway by base URL, and let it route per request. The gateway would then call a second official client as its inference worker, so every request crosses two vendor clients. It also adds a Rust build and its signing to a TypeScript repository. Revisit only if turn-level switching proves too coarse in use.

## 3. Workstreams

| Id | Workstream | Size | Needs | Section |
|---|---|---|---|---|
| B | Base: replay on upstream, CI, tests, branding, rules | L | | 5.1, 14 |
| P | macOS and Windows | L | B | 9 |
| U | Auto-update: app, server, managed tools | M | B, P (signing) | 8 |
| MR | Mesh: roles, scopes, version handshake, less polling | M | B | 5.2 |
| MT | Managed tools service | M | B | 5.4 |
| FJ | Fleet journal over Mesh | L | MR | 5.5 |
| AC | Accounts and multi-account switching | L | MT | 6.1 |
| AR | Account replication | L | FJ, AC | 6.2 |
| FB | Fallback routing | M | AC | 6.3 |
| AE | Auto effort | S | B | 6.4 |
| AM | Auto model selection | M | AC | 6.5 |
| PW | Prewalk | M | FB (shares the handoff path) | 6.6 |
| FG | Forge on managed `gh` and `glab` | L | MT, AR | 7 |
| MO | Mobile | XL | MR, P (macOS build host) | 10 |
| RA | Radio | S | B | 11 |

## 4. Order of work

| Milestone | Contents | Outcome |
|---|---|---|
| M0 | B, and spikes S1 to S4 (section 15) | The prototype on current upstream, with CI green and the risky assumptions tested |
| M1 | P, U | A signed, self-updating desktop app on Linux, macOS and Windows that pairs over Mesh |
| M2 | MR, MT, FJ (policy domain only) | Paired machines share settings; tools install themselves |
| M3 | AC, AR | Sign in once; every paired machine can use the account; switch accounts by hand |
| M4 | FB, AE, AM, PW | Turns move to another account or model by themselves |
| M5 | FG | `gh` and `glab` work on every paired machine with no local login |
| M6 | MO | Phone app |
| Any time after M0 | RA | Radio. It touches nothing else and is a good first change |

M1 comes before the feature work because every later milestone ships through the updater, and because Windows and macOS shape the IPC and signing choices.

## 5. Foundations

### 5.1 Left over from the prototype (workstream B)

These are in REPORT.md and must be closed before the fork is more than a prototype:

- 608 standalone "T3" mentions remain. The wordmark component and the `assets/` icons are still T3's. `TRADEMARK.md` requires the fork's own branding.
- Tests for removed features do not typecheck: server 374 errors, client-runtime 330, shared 20, desktop 17, contracts 14, web about 10. No test suite has been run.
- `scripts/build-desktop-artifact.ts` has 7 type errors and does not ship the Mesh helper.
- All of `.github/workflows/` was removed.
- Translations are keyed by a hash of the English text. Other locales are unchecked.
- The policy keys for Connect, telemetry and updates are inert. Section 8 reuses the updates key.
- Add Noli's rules to the fork's `AGENTS.md`: the 11 rules and review checklist in `noli:PERFORMANCE.md`, and the UI rule that the timeline is for reading and the message dock is for decisions. Every design below assumes them.

### 5.2 Mesh (workstream MR)

| Gap | Change | Where |
|---|---|---|
| A paired controller gets terminals, files and loopback tunnelling | Give each controller a scope preset chosen at approval: full control, or chat only | `apps/server/src/mesh/MeshSessions.ts:15` (`MESH_CONTROLLER_SCOPES`); `apps/web/src/components/settings/MeshSettings.tsx` |
| No fleet-sync grant | Send `role` with `pair_approve`. Mesh Core accepts `control` and `control_fleet_sync` and defaults to `control` | `apps/server/src/mesh/Mesh.ts:163`; `mesh-core:mesh/state.go:23-24`, `mesh-core:internal/desktop/control.go:29-31,120-123` |
| No version check between machines | Return protocol and build versions from `/api/mesh/session`; refuse with `client_update_required` or `server_update_required` | `apps/server/src/mesh/Mesh.ts:94-127`; pattern in `noli:crates/noli-client/src/protocol.rs:60-70` |
| The client polls (2 s, 5 s, 20 s) | Push Mesh status over the existing WebSocket. The helper's control socket has `status` but no wait; the mobile C ABI has `noli_mesh_status_wait`. Add the same to the helper, or poll only while a client is subscribed | `apps/web/src/mesh/state.ts`, `apps/web/src/connection/platform.ts`; `mesh-core:internal/desktop/control.go:100` |
| A controller learns of revocation on its next dial | Close that controller's live sockets when the grant goes | `apps/server/src/mesh/MeshIngress.ts` |
| Linked environments are loopback only | Point `PeerLinks` at a `MeshForward` port | `apps/server/src/peer/PeerLinks.ts` |

How the server learns a controller's role from the helper's `status` is `[INFERENCE]`: Mesh Core stores the role, and Noli's own client does not read it.

Noli does **not** use the helper's separate context endpoint for replication. It uses the ordinary paired tunnel (`noli:crates/noli-mesh/src/lib.rs:216`). The context endpoint is for cross-machine context references (section 12, item 7).

### 5.3 Secret store

`apps/server/src/auth/ServerSecretStore.ts` writes files with mode 0600 in a 0700 directory. `apps/server/src/provider/ProviderCredentialStore.ts:12-16` already keeps managed Codex sign-ins there under `provider-auth-<sha256(driver, instanceId)>`. Use it as the vault for every account in this plan.

On Windows `chmod` protects nothing. Either create the files with an owner-only access list, or use Credential Manager as Noli does (`noli:crates/noli-platform/src/credentials.rs`). Decide during workstream P.

### 5.4 Managed tools (workstream MT)

One service that installs and updates the binaries the server depends on. It is a TypeScript port of the rules in `noli:crates/noli-server/src/provider_cli_updates.rs` (1,399 lines) and `release_http.rs` (334 lines).

**Rules, all from Noli:**

- Resolve a version, then fetch a digest from the publisher: npm `dist.integrity` (SHA-512) or a release checksum file (SHA-256).
- Download with redirects limited to a host allowlist. Verify the digest before anything is executed.
- Extract in-process. Refuse links. Cap entries (4,096) and total size (2 GiB).
- Never run package lifecycle scripts.
- Run `--version` in an isolated home with a cleared environment.
- Rename into `releases/<version>-<id>/`, write `provenance.json`, then swap `active.json` atomically. Keep the previous release for one manual rollback.
- Checks never install. Installing is a user action, or an explicit "install when idle" setting (section 8).

**Layout:** `<base>/managed/<tool>/{releases/, active.json, install.lock}`.

**Tools:**

| Tool | Source | Digest | Replaces |
|---|---|---|---|
| Codex | npm platform package named by the wrapper's `optionalDependencies` | npm SHA-512 | `apps/server/src/provider/CodexInstallation.ts:167` |
| Claude Code | npm platform package | npm SHA-512 | `apps/server/src/provider/Drivers/ClaudeMaintenance.ts:103` |
| `gh` | GitHub release of `cli/cli` | Release checksum file `[INFERENCE]` | Bare `gh` on `PATH` |
| `glab` | Release of `gitlab-org/cli` | Release checksum file `[INFERENCE]` | Bare `glab` on `PATH` |
| `noli-mesh` | Pinned at build time by `mesh/mesh-core.lock.json` | SHA-256 and size per target | Stays bundled; updates with the app |

T3's maintenance code (`apps/server/src/provider/providerMaintenanceRunner.ts:58,70`, `packages/provider-core/src/server/maintenanceResolver.ts:134`, `ProviderLatestVersions.ts:21`) already checks and updates vendor CLIs, and reaches npm, `releases.openai.com` and `downloads.claude.ai` to do it. Make the managed service the installer, and make each driver's default `binaryPath` resolve to the active managed release. A user who sets `binaryPath` keeps their own binary.

Noli's Gateway notes say managed client upgrades must be coordinated across the fleet, because a credential written by a newer client may not load in an older one. Show version skew in Settings and offer "Update all machines".

### 5.5 Fleet journal (workstream FJ)

Replication of state between paired machines. Port the design of `noli:crates/noli-gateway/src/replica/` and `secrets_sync/`, not the code: `noli:crates/noli-server/src/gateway/replica.rs` is 5,705 lines that mix replication with capability probing, telemetry, icons and forge renewal.

**No interoperation with Noli 0.1.0.** The fork signs with its own protocol tag. Moving a fleet means updating every machine and signing in once. An importer for an existing Noli vault is possible later and is not planned.

**Transport.** Each machine dials every server it is paired to (outgoing) over the existing Mesh route and calls one new ingress-only route, `POST /api/mesh/replica`. The call carries an envelope each way, so one dial replicates in both directions. The route requires a Mesh session whose controller holds `control_fleet_sync`. The ingress gate in `apps/server/src/mesh/http.ts` must admit it for those sessions only.

**Journal** (keep these properties):

| Property | Noli source |
|---|---|
| `Operation{id{author, seq}, group, domain, key, payload, context, signature}`; Ed25519 over a tagged tuple; each author's chain has no gaps | `replica/ops.rs:30,44` |
| `Envelope{protocol, group, sender, frontier, authors, operations, more}`; at most 256 operations or 1 MiB per domain | `replica/exchange.rs:12,13,21,75` |
| A different operation at an existing id is equivocation and is refused; operations from unauthorised authors are kept apart | `replica/journal.rs:312` |
| The projection and the receipt are written in one SQLite transaction | `replica/journal.rs:418` |
| A machine that lost its journal does not sign until peers echo its own operations back | `replica/journal.rs:153` |
| Grants per peer and per domain; only a local admin changes them, never a Mesh caller | `replica/domains.rs:13,43,131`; `noli:crates/noli-server/src/gateway/rpc_fleet.rs:34` |
| Policy conflicts stay visible; they are not resolved by last writer | `policy/settings.rs:290` |
| Version 1 codecs refuse unknown fields; changes ship as a new wrapper | `noli:crates/noli-server/src/gateway/replica.rs:2275` |

**Domains in the fork:** `policy` (routing policy and shared settings), `accounts` (metadata), `secrets` (sealed credentials and the refresh lease), and later `usage` and `skills`.

**New files:** `apps/server/src/fleet/{FleetIdentity,FleetJournal,FleetExchange,FleetPeers,FleetSecrets,FleetSync,http}.ts`.

**Implementation notes:**

- Ed25519, X25519, ChaCha20-Poly1305 and HKDF-SHA256 are all in `node:crypto`. No new dependency.
- Noli signs "the JSON of a tuple". Define canonical JSON (key order, number form, no whitespace) in one function and test it with fixed vectors.
- Put the journal in its own SQLite file with its own migrations. Upstream numbers its migrations in `apps/server/src/persistence/Migrations`, and fork migrations there will collide.
- One writer, a read-only reader pool, and work proportional to new operations (Noli rules 5 and 7).
- Wake the sync worker on local change and on a long-poll from peers. Noli's fallback poll is 300 s.

**Never leaves the machine:** signing and sealing private keys, plaintext credentials, accounts marked "This machine only", proxy and header rules, paths, replica approvals and domain grants.

## 6. Provider accounts and routing

### 6.1 Accounts and multi-account switching (workstream AC)

**What T3 has.** Settings map `providerInstances[id]` to `{driver, environment, config}` (`packages/contracts/src/settings.ts:1657`). A thread stores `ModelSelection{instanceId, model, options}` (`packages/contracts/src/modelSelection.ts:9-23`). The user can already add several Codex accounts (`AddCodexAccountDialog`) and switch a thread between instances. Whether the native session resumes depends on the continuation key:

| Driver | Key | Result |
|---|---|---|
| Codex | `codex:home:<sharedHome>` (`apps/server/src/provider/Drivers/CodexHomeLayout.ts:68,77`) | Accounts that share `homePath` and differ in `shadowHomePath` resume each other |
| Claude | `claude:home:<realpath>` (`apps/server/src/provider/Drivers/ClaudeHome.ts:154`) | Only instances on the same home resume each other |
| Others | `<driver>:instance:<id>` (`packages/provider-core/src/server/driver.ts:113`) | Never |

**What is missing.** An account as a thing separate from instance config; pools of interchangeable accounts; a rule for picking one; picking one automatically.

**Design.**

- **Account record:** `{id, kind, label, identity{email, plan, host, login}, state: ready | needs_sign_in | disabled | withdrawn, scope: fleet | this_machine, enabled, order, weight, credentialGeneration}`. `kind` is `claude`, `codex`, an API key for a driver, `github` or `gitlab` (section 7). The id is the same on every machine.
- **Projection to instances.** `apps/server/src/provider/ProviderInstanceRegistry.ts:36` merges `settings.providerInstances` with one generated instance per ready account. The instance id derives from the account id, so a thread's selection means the same account on every machine. Generated instances are not written back to settings.
- **Homes.** One managed home per driver, shared by all its accounts, so any account can resume any session:
  - Codex: shared `homePath`, and a `shadowHomePath` per account holding only `auth.json`. This is T3's existing layout (`settings.ts:767-785`).
  - Claude: one managed `CLAUDE_CONFIG_DIR`, and the account's access token in `CLAUDE_CODE_OAUTH_TOKEN`. Noli launches Claude Code this way (`noli:crates/noli-gateway/src/provider/native_cli/claude.mjs:485-505`). It also avoids the macOS Keychain entry that Claude Code names after the directory path (`ClaudeHome.ts:162`). Spike S1.
- **Sign-in.** Keep T3's sign-in screens (`ProviderAuthenticationSection`, `ProviderAuthTerminal`, `ChatGptConnectionButton`). After a sign-in, export the vendor credential into the vault and remove it from the home. The native formats and the export, import and refresh calls are in `noli:crates/noli-gateway/src/auth/native.rs` (177 lines) and the `credentials`, `importCredentials` and `refresh` methods of `native_cli/{worker,claude,codex}.mjs`. Those scripts are plain JavaScript; drop their `infer` path.
- **Launch with access only.** A session gets the access token without the refresh token (`allowRefresh:false` in `noli:native_cli/host.rs:288-296`). Only the refresher rotates tokens (section 6.2). Without this, two sessions holding the same refresh token invalidate each other.
- **Account router.** New `apps/server/src/accounts/AccountRouter.ts`, a port of `noli:crates/noli-gateway/src/router/modes.rs` (167 lines) and `cooldown.rs` (346 lines):
  1. Drop accounts that are disabled, cooling down, or out of quota for this model (`packages/shared/src/usageLimits.ts:27`, `exhaustedUsageWindow`).
  2. If the thread's last account is still eligible, keep it. This preserves native resume and the provider's prompt cache.
  3. Otherwise pick by schedule.

| Schedule | Per turn | Ship |
|---|---|---|
| Your order | Lowest `order` first | First |
| One at a time | Drain one account before the next | First |
| Balanced | Weighted by weight and headroom | First |
| Expiring soonest | Account whose allowance resets soonest | First |
| Subscriptions first | Subscriptions before API keys | First |
| Save for later, Lowest cost | Need pricing data (section 12, item 5) | Later |
| Take turns, Fastest | Tuned for requests, not turns | Not planned |

  Cooldowns, from `noli:router/cooldown.rs:313`: rate limited, exponential from 1 s to 30 min; quota exhausted, until the reported reset; auth or forbidden, 30 min; not found, 12 h; overloaded or transient, 60 s.

- **Where it runs.** `Orchestrator.dispatchMessage` sets `modelSelection = command.modelSelection ?? projection.thread.modelSelection` at `apps/server/src/orchestration-v2/Orchestrator.ts:8034`. Insert one resolver call there. It returns a concrete selection and the reasons; the run records both in `run.created` (`:8820`). Sections 6.3 to 6.6 extend the same resolver. Keep its logic outside `Orchestrator.ts`, which is 18,891 lines and where upstream changes most.
- **Thread setting.** A thread can pin an account or choose "any account" for a provider. Represent "any" as one virtual instance per driver that the resolver maps to a real one.

**UI.** Settings → Providers lists accounts with state, plan, usage windows, order, weight, enabled and "This machine only". The composer shows the account a turn used. A switch appears in the timeline as a read-only row next to T3's `modelSwitch` divider (`apps/server/src/orchestration-v2/modelSwitch.ts:38`).

**Not the same thing:** `LoadBalancingSettings` balances new threads across *machines*. `apps/server/src/provider/CodexChatGptHandoff.ts` moves one ChatGPT sign-in between environments; replication replaces it.

### 6.2 Account replication over Mesh (workstream AR)

Port the design of `noli:crates/noli-gateway/src/secrets_sync/{mod,seal,lease}.rs` (738, 454 and 99 lines) on the fleet journal.

- **Operations:** `Key` (a machine's sealing key), `Envelope` (a sealed credential), `Lease`, `Withdraw{retain_local}`, `Reenable`, `NeedsSignIn`, `Grant`. Only ciphertext types can be serialised; Noli enforces that with a compile-fail test.
- **Sealing** (`seal.rs:256,279`): a random 32-byte content key encrypts the credential with ChaCha20-Poly1305, with `(group, account, version, author)` as associated data. For each recipient, an ephemeral X25519 agreement and HKDF-SHA256 derive a key that wraps the content key.
- **Recipients:** machines that published a key, hold the secrets grant and are not revoked. A machine can veto a recipient.
- **One refresher.** A lease per account, 15 minutes long (`lease.rs:7`). Only the holder rotates the token. Others ask the holder to refresh and receive the result through normal sync. Takeover needs the holder unreachable for longer than the lease and the credential within 2 minutes of expiry. Noli states this is not partition-proof (`noli:docs/gateway/inventory.md:36`); two refreshers in a split fleet cost one sign-in.
- **Sessions follow the credential.** When an account's `credentialGeneration` changes, a running session keeps its token until its turn ends, then relaunches with the new one. An auth failure inside a turn triggers one refresh and one resume. Spikes S1 and S2 decide whether this is enough for long turns.
- **Scope.** "This machine only" accounts are never published. `Withdraw{retain_local: false}` is a permanent tombstone; `true` keeps the account on its author only.
- **Admission.** Pairing is not enough. The host approves fleet sync per controller (section 5.2), and each domain has its own grant.

**UI.** Settings → Mesh, per paired machine: "Share accounts and settings", with a switch per domain. Settings → Providers, per account: "This machine only", and which machine holds the refresh lease.

### 6.3 Fallback routing (workstream FB)

**What T3 has.** `fallbackModelSelection` (`settings.ts:1506`) is used only when a new thread's default model has no quota (`packages/shared/src/usageLimits.ts:81`). `UsageLimitRecoveryWorker` re-sends "Continue where you left off." after the reset, on the same selection. Background text generation already falls back across instances and models (`apps/server/src/textGeneration/TextGeneration.ts:118-152`). Nothing reacts to a failed turn by choosing another account or model.

**Policy.** A subset of `noli:crates/noli-gateway/src/policy/model.rs` (358 lines), stored in the `policy` domain with per-machine overrides:

```
RoutingPolicy {
  schedule
  keepConversationsTogether
  switchWhen { limitReached, modelUnavailable, overloaded, authFailed }
  switchBack: next_turn | when_available | never
  patience { maxWaitSeconds }
  chains: role -> { primary, effort, fallbacks[] }
  autoEffort, autoModel, prewalk          (sections 6.4 to 6.6)
}
```

Roles in the fork: `default` (threads), `title` and `commit` (today's `textGenerationModelSelection`), `judge` (sections 6.4 to 6.6), and `review` and `council-1..3` if section 12 item 4 is taken. On migration, `fallbackModelSelection` becomes the first fallback of the default chain.

**Failure reason.** Classes today are `usage_limit | provider_error | transport_error | permission_error | validation_error | unknown` (`packages/contracts/src/orchestrationV2.ts:1833`). Overload is not separate: Claude's 529 is `provider_error` with `retryable: true` (`ClaudeAdapterV2.ts:5380,5633,5673`). Add an optional `reason` (`overloaded`, `model_unavailable`, `auth`) to the failure. A new field merges with upstream more easily than new classes. Set it in `makeProviderFailure` (`packages/provider-core/src/server/failure.ts:329`), `ClaudeAdapterV2.ts:5591` and `CodexAdapterV2.ts:1399,1410`.

**Mechanism.** When a root run's failure is final:

1. Ask the fallback service for the next step, in this order:
   - the same model on another account in the pool: native resume, no history replay;
   - the next model in the chain on the same driver: `switch_model_in_session` or `restart_and_resume`;
   - the next model on another driver: `create_with_handoff`, which replays a budgeted transcript (`apps/server/src/orchestration-v2/ContextHandoffService.ts:511`).
2. Dispatch a continuation that names the failed run. Generalise `usageLimitContinuationOfRunId`; the guard near `Orchestrator.ts:7790` refuses a continuation on a different selection `[INFERENCE]`.
3. Record the reason on the new run and show a read-only timeline row.

`ProviderSwitchService.plan` (`ProviderSwitchService.ts:64`) and `decideProviderSessionTransition` (`ProviderSessionTransitionPolicy.ts:32`) already choose between those transitions.

**Limits.**

- At most three fallbacks per user turn (Noli allows three rounds).
- No fallback on `validation_error`, or on `permission_error` that is not an auth failure.
- A cross-driver handoff is refused while the thread has live background work (`Orchestrator.ts:9024-9042`). Then wait, or stay.
- If nothing is eligible, T3's wait-for-reset behaviour applies unchanged.
- Switch back: at the next user turn the resolver returns to the primary once its cooldown has passed, unless `switchBack` is `never`.

In Noli, `SwitchBack` and `RouterConfig::fallbacks` have no effect inside the gateway; OMP implements them. The fork implements them itself.

### 6.4 Auto effort (workstream AE)

**In Noli** the default effort is `"auto"` (`noli:policy/model.rs:356`). Noli passes it to OMP, whose classifier picks a level for each prompt with the `judge` role, capped by `providers.autoThinkingMaxEffort`. The fork has no OMP, so it needs its own classifier.

**Design.**

- Add `auto` as a value of the effort option in `ProviderOptionSelection` (`packages/contracts/src/model.ts:56`) for models that expose effort levels.
- New `apps/server/src/routing/AutoEffort.ts`. For each new user turn it asks the `judge` role for `{effort, confidence}` through `TextGeneration.generate` (`TextGeneration.ts:80`), whose runner accepts an `outputSchema`.
- Choices are the model's own levels, capped by a "highest automatic effort" setting.
- Run it in the resolver of section 6.1, in parallel with the rest of turn setup. Record the resolved level on the run; the adapters already translate a level (`CodexAdapterV2.ts:984`, `ClaudeAdapterV2.ts:2723`).
- Classify only new user-written tasks. Skip steering, acknowledgements and automatic continuations (OMP's rules).
- Fail open: a timeout (4 s), an error or a malformed answer leaves the model's default level.

**Risk.** Changing effort between turns must not restart the native session or discard the provider's prompt cache. Check what each adapter's `planSelectionTransition` returns for an effort-only change before shipping.

### 6.5 Auto model selection (workstream AM)

Port `noli:crates/noli-server/src/auto_model.rs` (449 lines) and the benchmark snapshot `noli:crates/noli-gateway/src/benchmarks/bundled/{models.json,provenance.json}` (464 KB) with `benchmarks/schema.rs`.

**What it does.** Once, before a thread's first launch, it chooses a model and an effort together:

1. Candidates are models on signed-in accounts that have quota left and fit the task (context size, images).
2. Build the Pareto frontier of intelligence against cost per task from the snapshot, at most 24 entries. Token prices are deliberately not used.
3. A judge picks `{candidate, reason}` from the frontier, given at most 12 KiB of the task. Timeout 20 s.
4. On any failure the thread uses the default selection.

**In the fork.**

- New `apps/server/src/routing/AutoModel.ts`, called by the resolver when a thread's selection is "Auto" and the thread has no run.
- The result is stored as the thread's concrete selection, with the reason shown as a read-only timeline row. Later turns do not re-choose.
- Add "Auto" to the model picker and a "use Auto for new threads" setting (Noli: `AutoModelPolicy{enabled, default_for_new_threads}`).
- When Auto chose the effort, auto effort does not run on that first turn. Prewalk is off while a thread is on Auto (Noli's rule, `noli:app/src/lib/chat-defaults.ts:77`).
- The snapshot ships in the app and updates with it. No call-out.

### 6.6 Prewalk (workstream PW)

**In Noli** prewalk is an OMP feature that Noli configures (`noli:crates/noli-adapter-omp/src/prewalk.ts`, 464 lines, all OMP session calls). The planning model inspects the repository and makes a todo list. At the first edit, OMP switches the same session to a cheaper model, which continues from a checklist. It is one-shot. Auto-prewalk asks a judge whether a task suits it and arms only at probability 0.70 or more.

**Why it cannot move as is.** OMP owns the agent loop and can change model between two assistant messages. In T3 the vendor agent owns the loop, and a turn is its whole run.

**Design.**

- **First version: hand off at the turn boundary.** T3 has an interaction mode `plan` (`packages/contracts/src/providerPolicy.ts:45`) and `sourcePlanRef` on dispatch (validated at `Orchestrator.ts:8357-8381`). The client can send it (`packages/client-runtime/src/operations/commands.ts:902`), but no web caller does.
  1. An armed turn runs in plan mode on the planning model.
  2. When it ends with a proposed plan, the server dispatches the implementation turn on the target model with `sourcePlanRef` and an implementation checklist (`packages/provider-core/src/server/runtimeInstructions.ts`).
  3. Within one driver this is a model switch inside the session. Across drivers it is a transcript handoff, which costs a replay; default the target to the same driver.
- **Settings:** `prewalk{enabled, from, into, auto: off | suggest | on}`. Noli's default target is `@smol`.
- **Auto-prewalk:** the same judge call as auto effort, with OMP's three routes (`prewalk`, `primary`, `direct`), the 0.70 threshold, and fail open.
- **Manual selections win.** Choosing a model or effort during the handoff cancels it.
- **Later, for Claude only:** switch model inside a running turn at the first edit, if the Agent SDK allows a model change on a live query `[INFERENCE]`. Spike S5.

**Difference to state in the UI:** in Noli the planner begins the change before handing off. In the fork it hands off when the plan is complete.

## 7. Forge (workstream FG)

**Direction.** Stop where Noli's forge and Tasks are today. Treat `gh` and `glab` the way section 6 treats Claude Code and Codex: a managed binary, a private profile per account, credentials in the vault, replicated over Mesh, one refresher.

**Noli today, not ported:** `noli:crates/noli-forge` (36.0k lines), server `forge_*.rs` (18.1k), core `forge*` and `task*` (10.6k), server `task_*` (8.8k). It uses native HTTP with its own GitHub App and GitLab OAuth sign-ins and a durable approval journal, and never runs `gh` or `glab`.

**T3 today.**

- GitHub: the token comes from a saved Settings token, the "T3 Code for GitHub" device sign-in, `GH_TOKEN`, or `gh auth token`, in the order at `packages/source-control-github/src/server/GitHubCredentials.ts:236-268`. Every later call is REST or GraphQL.
- GitLab: everything runs through `glab` (`packages/source-control-gitlab/src/server/GitLabCli.ts:551-575`). T3 never holds a GitLab token.
- Both binaries are bare names on `PATH`. Children inherit the server's environment, which on desktop is the user's login shell.
- GitHub can choose an account per host. GitLab has one login per host.
- `gh` reads its token from the keyring and leaks `dbus-launch` processes on headless hosts (`packages/source-control-github/src/server/gitHubCliProcess.ts:6-12`).

**Design.**

1. **Managed binaries.** `gh` and `glab` come from section 5.4. Replace the `command` literals and discovery `executable`s with the active managed path. All spawns go through `SourceControlHost.process.run` (`packages/source-control-core/src/server/SourceControlHost.ts:16,83`), which already takes `env`:

   | Injection point | Covers |
   |---|---|
   | `makeGhProcess.run`, `gitHubCliProcess.ts:44` | Every `gh` spawn but one |
   | `GitHubHttpClient.ts:18-31` | `gh config get http_unix_socket`; route it through `makeGhProcess` |
   | `GitLabCli.run`, `GitLabCli.ts:561` | Every `glab` spawn outside discovery |
   | Discovery, `packages/source-control-core/src/server/discovery.ts:214,290` | Version and auth probes |

2. **Private profile per account.** `<base>/forge-clients/<accountId>/{gh,glab}` is set as `GH_CONFIG_DIR` or `GLAB_CONFIG_DIR`. The environment is built, not inherited: no `GH_TOKEN`, `GITHUB_TOKEN`, `GH_HOST`, `GITLAB_TOKEN` or `OAUTH_TOKEN` from the user's shell. Nothing in the fork sets those config-directory variables today; they arrive only by inheritance from the desktop app.
3. **Credentials in the vault.** A forge account is an account record of kind `github` or `gitlab` with `identity{host, login}`. The server writes the profile's config file from the vault when the credential changes, with mode 0600, in the tool's file-storage form so no keyring or D-Bus is involved. Machines that do not hold the refresh lease get the access token only.
4. **Sign-in through the official client.**
   - GitHub: `gh auth login --web` in the private profile is a device flow. It prints a code and a URL, so it works for a remote machine. Read the token back, store it, and clear the file.
   - GitLab: a personal access token pasted in Settings, or `glab auth login`. glab's browser sign-in returns to a loopback port, so it works only on the machine with the browser `[INFERENCE]`. Sign in on the machine you are at; replication carries the account to the rest.
5. **Refresh.** GitHub tokens issued to `gh` do not expire `[INFERENCE]`. GitLab OAuth tokens expire after about two hours and rotate their refresh token `[INFERENCE]`, so GitLab OAuth accounts use the lease of section 6.2. The refresher runs one `glab` call in a separate profile that holds the refresh token, then reads the rotated pair back into the vault. Spike S4.
6. **T3's HTTP GitHub client** takes the token from the vault. Add a `managed` source ahead of `settings | app | env | gh` in `GitHubCredentials.ts:37` and `GitHubRequestPolicy.ts:308-337`.
7. **Agent shells.** When the server starts a provider session for a thread, put the managed binaries first on `PATH` and set `GH_CONFIG_DIR` and `GLAB_CONFIG_DIR` to the profiles bound to that thread's project. An agent's own `gh pr create` then works on a machine where nobody ever ran `gh auth login`. The agent can read the token from that profile, as it can today with `gh auth token`.
8. **Git over HTTPS.** Clone and push use the user's git credential helper today. Add `credential.helper` pointing at the managed `gh auth git-credential` or `glab auth git-credential` through `serverGitConfigEnv` (`apps/server/src/vcs/VcsProcess.ts:255-277`). SSH remotes are unaffected.
9. **Binding.** `sourceControlHosts[kind].hosts{host:{account}}` selects per host. Add a per-project override, and show the repository and acting account wherever a write happens.
10. **Remove.** The "T3 Code for GitHub" sign-in (`GitHubAppSignIn.ts`, `SourceControlAppSignInSettings.tsx:84`) depends on T3's GitHub App registration and name. Turn the `env` and `PATH` sources off by default, behind one setting: "Use this machine's own `gh` and `glab` login".

**Kept from T3 unchanged:** pull request and issue tools (`apps/server/src/mcp/toolkits/pullRequests/`), workflows (`apps/server/src/workflows/`), `pullRequestWatch.ts`, `ThreadSettlementService.ts`, and the other providers (`az`, `fj`, `cafe`, Bitbucket), which stay on the user's own tools.

**Lost against Noli, on purpose:**

- Approval of each write against its exact payload, the approval journal and its reconciliation. T3 gates write tools only by client capability (`apps/server/src/mcp/McpToolAccess.ts:223`); its one prompt is for push hooks.
- Releases and tags, attestations, variables, boards, work items and CI-log consent.
- Tasks: admission, manual Start, schedules, watchers, dispatcher, coordinator, snapshots. T3's workflows are the replacement.

If write approval is wanted later, it belongs in `McpToolAccess.writesWithCapability` with the prompt in the message dock. It would not cover an agent running `gh` in a shell.

## 8. Auto-update (workstream U)

**Noli has no app self-updater.** `noli:app/src-tauri/Cargo.toml` has no updater plugin, and builds are installed by hand from GitHub Releases. Noli's servers check every 15 minutes for new OMP, bridge, Codex and Claude Code versions and install only on a click, per machine. So this workstream has three parts, and only the third is a port.

**1. The desktop app: restore T3's updater.** At base it checked 15 s after start and then hourly, downloaded on request, and restarted to install.

| Restore from base | Role |
|---|---|
| `apps/desktop/src/updates/DesktopUpdates.ts` (1,561 lines), `updateMachine.ts`, `updateChannels.ts`, `releaseNotes.ts`, `DesktopUpdatePolicy.ts` | Service, state machine, channels, managed policy |
| `apps/desktop/src/electron/ElectronUpdater.ts` | Wraps `electron-updater` (AppImage, deb, macOS, NSIS) |
| `apps/desktop/src/ipc/methods/updates.ts`; update types in `packages/contracts/src/ipc.ts` | Renderer bridge |
| `packages/shared/src/cliRelease.ts` | Release repository (`pingdotgg/t3code` at `:6`), channels, feed file names |
| `scripts/merge-update-manifests.ts`, `scripts/lib/update-manifest.ts`, `scripts/mock-update-server.ts` | Feed manifests and a local mock feed |
| The `electron-updater` dependency; the GitHub `publish` block and the unversioned AppImage name in `scripts/build-desktop-artifact.ts` (base `:2740`, `:2998`) | Build side |

Changes: point the release repository at Noli's. Wire `ManagedUpdatesPolicy` (`packages/contracts/src/managedPolicy.ts:47-56`, still in the fork and inert) back in, so an administrator can turn updates off or set a feed. Add a user setting to turn checks off. Add "Download and install automatically when idle"; the base only downloads on request.

**2. Servers on other machines.** Restore `base:apps/server/src/cli/update.ts`, `base:apps/server/src/desktopUpdate/` and the `ServerSelfUpdate` calls removed from the contracts. Publish headless server archives with `SHA256SUMS` on the same release, as Noli does, in place of T3's npm launcher. Settings → Machines gets an Update button per machine and "Update all", sent to each machine's own server. The version handshake of section 5.2 blocks a pairing that is too far apart and says which side to update.

**3. Managed tools.** Section 5.4. A check loop with jitter, check on demand, a notice per machine, and install on click or when idle.

**Release pipeline.** Restore `base:.github/workflows/release.yml` and `release-desktop.yml`. Drop the npm and AUR jobs. Keep the `SHA256SUMS` step and the `update_feed` job; that job exists because GitHub's release feed lists only the 10 newest tags.

**Signing.** macOS needs a Developer ID signature and notarisation; Noli signs but does not notarise. Windows can ship unsigned at first, with SmartScreen warnings, or use Azure Trusted Signing as base T3 did. Variables are in `scripts/build-desktop-artifact.ts:1098-1103,1384-1395`.

**Call-outs this adds:** the release repository on GitHub for the app and servers, and the publishers of each managed tool. All can be turned off.

## 9. macOS and Windows (workstream P)

Upstream T3 builds for both (`PLATFORM_CONFIG` at `scripts/build-desktop-artifact.ts:152`: `dmg`, `AppImage`, `nsis`). The work is the Mesh pieces, the helper and CI.

**Shipping the helper, all systems.**

- The packaged server runs from inside an archive: the app's own on macOS and Linux, `server.asar` on Windows (`apps/desktop/src/app/DesktopEnvironment.ts:162-166`). A helper beside the server bundle would sit in that archive and could not be executed `[INFERENCE]`. Ship it as an extra resource, as the resource monitor is: `DESKTOP_EXTRA_RESOURCES` (`:1031`), `stageResourceMonitor` (`:2025`), `LINUX_REQUIRED_RESOURCE_EXECUTABLES` (`:1059`), the payload validators (`:2989`, `:3221`, `:3301`), and the runtime lookup in `apps/desktop/src/backend/DesktopBackendConfiguration.ts:166-191`.
- Pass the path to the server as `resourceMonitorPath` is passed (`apps/server/src/config.ts:99`). `apps/server/src/mesh/MeshHelper.ts:38-52` looks in `NOLI_MESH_BINARY`, beside the bundle, then `mesh/staged/`.
- `mesh/stage-helper.ts:330` already stages by target. The lock has `darwin-arm64`, `darwin-amd64`, `linux-amd64`, `linux-arm64` and `windows-amd64`.

**Windows.**

| Item | Detail |
|---|---|
| Named pipes | The endpoint is named by the socket path. A key file at that path holds 32 hex digits; the pipe is `\\.\pipe\noli-<sha256 hex of path>-<key>`. Contract: `noli:crates/noli-platform/src/ipc.rs`, `mesh-core:internal/desktop/pipe_name.go:21` |
| Control (the fork is the client) | `apps/server/src/mesh/MeshControl.ts:136-168`: read the key file, connect to the derived pipe. Mesh Core tells clients to check that the pipe's owner is their own user (`mesh-core:README.md:144`) |
| Ingress (the fork is the server) | `MeshIngress.ts:113-131`: write a private key file and listen on the derived pipe. The helper checks the pipe's owner is the current user before it sends anything (`mesh-core:internal/desktop/local_windows.go:104-133`). Node cannot set a pipe's access list. Spike S3 decides between plain Node, a small native addon, or a change in Mesh Core |
| Paths | `MeshPaths.ts:15,33-47,57-61` assumes `XDG_RUNTIME_DIR`, a socket-path length limit and `chmod` |
| Elevation | The helper refuses to run elevated. Detect it and say so |
| Architecture | The helper is x64 only. Windows on ARM needs emulation `[INFERENCE]` or a new Mesh Core target |
| Firewall | The helper listens on TCP. An unsigned helper shows an unknown publisher in the first-run prompt |
| Secrets | Section 5.3 |

**macOS.**

| Item | Detail |
|---|---|
| Architecture | There is no universal helper. Build one DMG per architecture, or join the two helpers with `lipo` for a universal app `[INFERENCE]` |
| Signing | Sign the helper with the hardened runtime inside the bundle and notarise the app. Noli signs it as `codes.noli.mesh` in `noli:app/scripts/prepare-server.ts` |
| Socket path | macOS allows shorter socket paths than Linux, and its temporary directory is long. Check the limit in `MeshPaths.ts:15` |
| Minimum system | The helper needs macOS 12.0 on Intel and 13.0 on Apple silicon (`mesh-core:README.md:204`) |
| Prompts | Expect the firewall prompt for incoming connections, and on recent macOS the local-network prompt `[INFERENCE]` |
| Keychain | Electron's `safeStorage` works here and on Windows. The prototype's keyring gap is Linux only: `DesktopConnectionCatalogStore.set` fails without one. Add a file fallback or a clear message |

**CI.** Restore the base workflows with a matrix like Noli's (`noli:.github/workflows/desktop-artifacts.yml`: macOS arm64 and x86_64, Linux amd64 and arm64, Windows x86_64). On each, run the prototype's checks against the packaged app: `.noli-prototype/checks/mesh-api.mjs` pair, route, revoke and helper-stop.

## 10. Mobile (workstream MO)

**What exists.**

- `apps/mobile` (Expo 58, React Native 0.88.1, 1,994 files) and `apps/mobile-nitro` (a UI trial, 1,035 files). Both are outside the workspace and still import relay modules the fork deleted. Pairing is by link, QR code or T3 Connect; pushes go through the relay.
- noli-mobile (Expo 58.0.22, React Native 0.88.1): about 130k lines of app code on Noli's protocol, and native modules `noli-runtime`, `noli-terminal`, `noli-radio`, `noli-vault`, `noli-qr-scanner`, `noli-voice` and others.
- Mesh Core's phone mode: a controller-only node behind a C interface (`mesh-core:bindings/c/noli_mesh.h`), shipped as an iOS xcframework (iOS 17 or later) and an Android AAR (API 26 or later).

**Decision.** Use `apps/mobile` as the app. It already speaks the fork's protocol through `packages/client-runtime`. noli-mobile's app code speaks Noli's protocol through the Rust `noli-client-mobile`, which cannot talk to a T3 server. Take from noli-mobile the Mesh half of `modules/noli-runtime`, the QR scanner, and the brand assets. Both apps are on the same Expo and React Native versions. Leave `apps/mobile-nitro` out of the workspace and untouched.

**Pieces.**

1. **Mesh node module.** From `noli-mobile:modules/noli-runtime`: `ios/{MeshCore,MeshRuntime,MeshRuntime+Node,MeshRuntime+Lifecycle,KeyProtector}.swift`, `android/.../{NoliMeshRuntime,NoliMeshNative,KeystoreKeyProtector,NetworkReporter}.kt`, `android/src/main/cpp/noli_runtime_jni.c` and `mesh-core.lock.json`. Leave out the Rust client parts (`ClientFacade.kt`, `MeshRuntime+Client.swift`, `RustFutures.swift`, `client-mobile.lock.json`).
2. **Loopback forwarder in native code.** `noli_mesh_dial` returns a socket descriptor and binds no port (`noli_mesh.h:389`). The module listens on `127.0.0.1` and dials once per accepted connection: a port of `apps/server/src/mesh/MeshForward.ts:41-64`. `apps/mobile/modules/t3-preview-tunnel` has the same kind of listener (`ios/T3SocksListener.swift`), including a restart on the same port after iOS suspends it.
3. **Session.** `POST /api/mesh/session` over one dialled stream, as `apps/server/src/mesh/Mesh.ts:94-127` does.
4. **Registration.** Emit a `BearerConnectionRegistration` with connection id `mesh:<instanceId>`, as the web client does (`apps/web/src/connection/platform.ts:269-292`). `BearerConnectionProfile` accepts only loopback URLs (`packages/client-runtime/src/connection/catalog.ts:18,28`), which the forwarder satisfies. `packages/client-runtime` needs no change; cleartext loopback is already allowed on both systems.
5. **Pairing screens.** Discover, start, show the emoji, confirm within 120 s. The QR hint only preselects a machine. Its decoder is `noli:packages/contracts/src/pairing-hint.ts` (118 lines, plain TypeScript); the encoder is `noli:crates/noli-mesh/src/pairing_hint.rs`, which the desktop side needs (section 12, item 6).
6. **Remove.** Clerk and relay code in `apps/mobile/src/connection/platform.ts:71-171`, relay push registration (`features/agent-awareness/remoteRegistration.ts:15-21`), and link pairing through the deleted `ConnectionOnboarding.registerPairing`. Add the app to the workspace.

**Rules from Mesh Core.**

- One Go runtime and one open node per process. Do not link `libtailscale` or a second Go library.
- The node needs a key protector (Keychain or Android Keystore) and a state directory excluded from backup.
- Android must report its network before the first enable and on every change. iOS reports an empty object on each path change.
- On background, suspend within 60 s; every open connection then ends. On foreground, resume and re-open.
- Every call except three may block. Keep them off the UI and JavaScript threads.

**Not in the first version.** Remote push notifications: they went through T3's relay, and noli-mobile has none either. Forge sign-in on the phone, which Noli also refuses. Radio on the phone: `noli-mobile:modules/noli-radio` can follow.

## 11. Radio (workstream RA)

An internet radio player in the sidebar, off by default. Noli adapted it from the hermes-agent desktop radio (MIT, Nous Research). Keep `noli:packages/presentation/src/radio/LICENSE` beside the code and list it in the licences panel.

| Noli source | Lines | Fork destination | Change |
|---|---|---|---|
| `packages/presentation/src/radio/radio.ts`, `radio.test.ts` | 255, 253 | `packages/shared/src/radio/` | None. Pure TypeScript behind `RadioNetwork`, `RadioStorage` and `ArtistLookupHost` |
| `app/src/lib/radio/player.ts`, `playback.ts` | 391, 87 | `apps/web/src/radio/` | Replace Svelte stores with atoms, as `apps/web/src/mesh/state.ts` does. Play through an `<audio>` element |
| `app/src/lib/components/RadioTool.svelte` | 182 | `apps/web/src/radio/RadioTool.tsx` | Rewrite in React. Put it by the Usage entry, `apps/web/src/components/sidebar/SidebarChrome.tsx:299` |
| `app/src/lib/components/settings/RadioSettings.svelte` | | A client setting in `apps/web/src/hooks/useSettings.ts` | "Show radio in the sidebar", default off. Showing it does not start playback |
| `app/src-tauri/src/radio.rs`, `radio_playback.rs`, `radio_output.rs` | 900, 250, 57 | Not ported at first | See below |

- **Playback.** Noli plays in a separate, non-persistent web view so media cannot disturb the conversation view. In the fork the desktop policy already allows it (`media-src ... http: https:` at `apps/desktop/src/electron/ElectronProtocol.ts:84`), so start with `<audio>` in the renderer. Move to a hidden window with an in-memory session only if playback stutters or stops on reload.
- **Level meter.** Noli decodes the stream a second time in Rust only to draw levels, because a page cannot read samples from another origin's stream. `player.ts` runs without native samples (`nativeSamplesAvailable`). Ship without them; add a desktop sampler later if the meter matters.
- **Network.** It connects to the stream hosts (Nightride FM, Radio Paradise, KEXP and others) and to MusicBrainz for artist lookups, only while in use. Add both to the list of things the fork reaches on user action.

## 12. What else in Noli is worth porting

Ranked. "T3 has" is from file names and a quick read, not a feature-by-feature comparison.

| # | Item | Why | Noli source | Fork state |
|---|---|---|---|---|
| 1 | Performance rules and UI rules | They cost nothing and decide how every item above is built | `PERFORMANCE.md`, `AGENTS.md` | Absent |
| 2 | OMP as a provider | Noli is built on OMP; the fork cannot run it. Without it, bundled skills, the reviewer and council agents and OMP's own prewalk have nowhere to run | `crates/noli-adapter-omp`, `managed_omp.rs` | T3 has a Pi driver (`packages/provider-pi`) and an ACP driver; OMP has `omp acp`. Registering it as a local ACP agent is the cheapest route |
| 3 | Skill management and the nine bundled skills | Install from a file, directory, archive or URL; enable and disable; per machine | `skill_install.rs`, `skill_operations.rs`, `bundled_skills.rs`, `docs/skills.md` | T3 reads skills per driver; no installer found |
| 4 | Review and council roles | `noli-reviewer`, `noli-council-1..3`, each on its own provider | `bundled_agents.rs`, `model_roles.rs` | Absent. Needs the roles of section 6.3 |
| 5 | Fleet usage, pricing, credit balances | One usage view for all machines; cost; the "Save for later" and "Lowest cost" schedules need it | `replica/usage.rs` (782 lines), `pricing/`, `quota/` | T3 has a per-machine Usage page and per-account usage windows |
| 6 | Mesh extras | QR pairing hint (needed by mobile), presence and device kinds, machine or fleet scope for settings | `crates/noli-mesh/src/pairing_hint.rs`, `mesh_presence.rs` (527 lines), `noli_preferences.rs` | Absent |
| 7 | Context references between machines | Read a thread on another machine with authority the target issues, without a tunnel | `context_references.rs`, `context_resources.rs` | T3 has local thread references and thread handoff between linked environments. The fork does not serve the helper's context endpoint |
| 8 | Linux packaging and the headless server | Flatpak, `.deb`, a server archive and a user service | `app/scripts/package-flatpak.ts`, `package-deb.ts`, `package-server.ts`, `headless-user-service.sh` | AppImage only |
| 9 | Pinned dictation models | Speech models pinned by digest | `app/src-tauri/src/dictation-models.json` | T3 has dictation and downloads models from Hugging Face on demand |
| 10 | OS keychain for server secrets | Section 5.3 | `crates/noli-server/src/secrets.rs`, `crates/noli-platform/src/credentials.rs` | Files |

**Already in T3; do not port:** snooze, archived threads, the message queue, themes and the theme editor, project icons, diagnostics, terminals, open in editor, attachments, thread titles, commit messages, subagent views, worktrees, settling a thread on merge, machine load balancing.

**Not assessed:** `git_actions.rs` (guarded git changes), `elevation.rs`, `private_packages.rs`, `storage.rs`, `onboarding.rs`.

## 13. What is not ported

- `noli-forge`, Tasks and their approval journal (section 7).
- The gateway's request path: protocol translation, the execution engine, the ledger, native clients as inference workers (section 2).
- Everything bound to OMP, unless item 2 above is taken: the managed OMP runtime, bridge updates, native settings sync, tool-report consent.
- The Tauri shell, the WebKit runtime build and the Svelte UI.
- Mesh SSH (`dial_ssh`, `ssh_proxy.rs`). Terminals and files already travel over the Mesh route.
- `noli-client-mobile` and the Noli wire protocol.

## 14. Upstream sync

The prototype is 1,253 files away from v0.1.15 (+10,249, −224,349). A trial merge of upstream `main` at `be97dbc7`, 1,206 commits later, conflicted in 314 paths: 225 were upstream edits to files the fork deleted, and 89 were content conflicts with 180 hunks.

- **Replay first.** Each week adds divergence, and this plan edits the files upstream changes most. Do it in M0, before any feature.
- **Script the deletions.** The 225 delete conflicts resolve the same way every time. Keep a list of removed paths and a script that re-applies it after each merge.
- **Keep additions apart.** New directories: `apps/server/src/{mesh,fleet,accounts,routing,managed}`, `apps/web/src/{mesh,radio}`. Each upstream file gets one call into fork code. The resolver of section 6.1 is one line in `Orchestrator.ts`.
- **Own storage.** A separate SQLite file for fork tables (section 5.5).
- **Rename at build time**, as now (`scripts/lib/product-name.ts`). Upstream spells "T3 Code" 773 times in 321 files.
- **Contracts.** Prefer optional fields to new variants in shared schemas.
- **Cadence.** Merge on a schedule with `git rerere` on. If it stops paying, declare a hard fork and rename identifiers once.

## 15. Spikes to run in M0

Each is small, and each can change a design above.

| Id | Question | Pass | If it fails |
|---|---|---|---|
| S1 | Claude: one shared `CLAUDE_CONFIG_DIR` and a per-account `CLAUDE_CODE_OAUTH_TOKEN` | Two accounts resume the same session; nothing is written to the Keychain; an expired token fails cleanly | One home per account; switching Claude accounts replays history |
| S2 | Codex: `auth.json` with no refresh token in a shadow home | Sessions run; expiry is a classifiable failure; the app-server does not rewrite the file | The refresher watches the file, or Codex accounts are not replicated |
| S3 | Windows: Node serves the ingress pipe and creates its key file | The helper accepts both | A small native addon, or the helper serves ingress |
| S4 | `gh` and `glab` in private profiles written from the vault | No keyring or D-Bus use; the access-only profile works; the refresh profile rotates the GitLab token | GitLab accounts are tokens only |
| S5 | Claude Agent SDK: change model inside a running turn | The model changes without a restart | Prewalk stays at the turn boundary |
| S6 | Replay the prototype on upstream `main` | The gates in `checks/gate.mjs` and the Mesh checks pass | Stay on v0.1.15 and accept a hard fork |
| S7 | Phone: the loopback forwarder across suspend and resume | Connections recover without a new pairing | A custom socket transport in `packages/client-runtime` |
| S8 | Updater against a draft release, three systems, helper inside | Each installs and the helper still runs | Per-system fixes before M1 closes |

## 16. Decisions for you

1. **Base.** Replay onto upstream `main` now (recommended), or stay on v0.1.15?
2. **Upstream.** Keep merging, or declare a hard fork after M1?
3. **OMP.** Keep it available as a provider (section 12, item 2), or leave it behind?
4. **Routing grain.** Accept turn-level switching, or pay for the gateway sidecar?
5. **Existing fleets.** No interoperation with Noli 0.1.0 and sign in once (recommended), or an importer?
6. **Mobile.** T3's app with noli-mobile's Mesh module (recommended), or keep noli-mobile's UI and rewrite its data layer?
7. **Updates.** Notify only, or install when idle? Which repository holds releases? Sign Windows builds from the start?
8. **Forge writes.** No approval, as in T3 (planned), or an approval gate on the write tools?
9. **Identifiers.** Keep `t3`, `~/.t3` and `T3CODE_*`, or rename once after a hard fork?
10. **Mesh Core.** May it change now? Three items want it: a status wait on the control socket, the role in status, and a Windows ARM target.
