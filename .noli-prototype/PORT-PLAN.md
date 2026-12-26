# Noli on T3 Code: port plan

Written 2026-12-11 and revised the same day against Noli's `staging` branch. It plans the move of Noli's features onto the fork in this branch (`noli-t3-prototype`: T3 Code v0.1.15, commit `4a68c841`, with Noli Mesh as the only remote route). [REPORT.md](REPORT.md) describes what the prototype already does and what it left open.

## How to read this

- **Paths.** `noli:` is `MelonSmasher/noli` at `staging`, commit `fa008266` (0.1.2). `mesh-core:` is `MelonSmasher/noli-mesh-core`. `noli-mobile:` is `MelonSmasher/noli-mobile`. A path with no prefix is in this fork. `base:` means the file exists at `4a68c841` and the fork removed it; restore it with `git show 4a68c841:<path>`.
- **`[INFERENCE]`** marks a claim taken from reading around the code, not from reading or running the thing itself. Each one is a check to make before building on it.
- **Sizes.** S: one seam and a new file or two. M: a new service with UI and tests. L: a new subsystem. XL: several subsystems.
- **Line numbers** were read on 2026-12-11 and will drift. `noli:` line numbers refer to `staging`.
- **Revisions on 2026-12-11.**
  1. The first version read a Noli `main` checkout from 2026-11-30 (`be9d051a`), 92 commits behind `staging`, and wrongly said Noli has no app self-updater. Section 8 is rewritten. Sections 5.2, 5.4, 5.5, 6.1, 6.3 to 6.5, 7, 12 and 14 to 16 are corrected.
  2. The owner set the harness direction: a short list of managed harnesses, and no OMP. Section 5.6 is new.
  3. Mesh SSH moved from "not ported" to the port list (sections 5.2 and 12).
  4. The owner answered six of the open decisions. Section 16 records them, and sections 5.2, 5.5, 5.6 and 8 follow them.
  5. Noli's Antigravity sign-in work, on an unpushed branch, was read and folded into sections 5.4, 5.6, 6.1 and 15. It is now kept in this repository (`.noli-prototype/reference/antigravity/`).
  6. The owner answered the remaining decisions: stable releases only, seamless switching, no approvals, Noli identity only, mobile outside this repository. Sections 5.7, 6.3, 7, 10, 14 and 16 follow them.
  7. A review for what the plan misses added section 17.
  8. The owner turned review gaps 1 to 6 into workstreams and decided voice: sections 5.4, 6.7 to 6.9, 8.4, 11.2 and 14.
  9. The owner cut the harness list to the three that can be qualified: Claude Code, Codex and Antigravity. Sections 5.4, 5.6, 6.1, 6.8 and 15 follow.
  10. The systems were cut to two, macOS on Apple silicon and Linux on x86-64. **This misread the owner and is reversed (2026-12-26):** the limit is for QA builds only. Section 9 has the rule; sections 5.2, 5.3, 8 and 15 were written under the mistake.
  11. The owner said Mesh Core changes are made as needed, without asking: section 5.2.
  12. The owner set how the work is run: fast, with tests written per change and run in bulk at promotion. Section 18 is new.
  13. The owner said build caches are kept between trains. Sections 18.1 and 18.2 are new.
  14. Section 18.3 is new: guards until the cut-over, and the subagent profiles.

## 1. The decisions this plan makes

Each is argued in the section named. Section 16 records what the owner has decided and what this plan assumed without asking.

1. **Routing moves from requests to turns** (section 2). Noli routes every model request through a gateway. T3 has no gateway: it runs each vendor's own agent. Accounts, fallback, effort, model choice and prewalk are therefore decided once per turn, in the orchestrator.
2. **Rewrite in TypeScript inside the T3 server. Do not embed the Rust gateway** (section 2).
3. **Qualified managed harnesses** (section 5.6): Claude Code, Codex, Antigravity and OpenCode, the harness for custom endpoints. Noli installs each client, owns its home and settings, and supplies its sign-in. There is no user-set binary or home, and nothing is imported from an existing home. Every other T3 driver stays in the code, as upstream ships it, but unreachable behind a fork-owned allowlist; more join it as they are integrated and qualified (owner, 2026-12-12). OMP is not added.
4. **One account is one provider instance.** Credentials live in the server's secret store and are handed to the vendor CLI at launch, without its refresh token (section 6.1).
5. **Fleet replication is a new protocol in the fork.** It keeps Noli's design and does not interoperate with Noli 0.1.x servers. Existing installs are replaced by clean installs (section 5.5).
6. **Forge: keep T3's source-control packages, and make `gh` and `glab` managed tools** with private config directories and replicated credentials. Noli's forge crate and Tasks are not ported (section 7).
7. **Auto-update: port Noli's desktop updater to Electron**, with its release feed, signed manifest, install journal and health check. T3's `electron-updater` flow is not restored (section 8).
8. **Prewalk becomes a plan-then-implement handoff at a turn boundary** (section 6.6).
9. **Stay on upstream's stable releases.** The prototype is already on the latest one, v0.1.15. Merge each later stable release; never `main` or a nightly (section 14).
10. **Noli identity only.** No T3 name, mark, identifier, path or host in the product. Credit appears only where it is required (section 5.7).
11. **Keep work moving.** When a provider runs out, the request continues on the next one with a quiet notice, not an error and a halt (section 6.3). Forge writes ask for no approval (section 7).
12. **New code goes in new directories**, with thin seams in upstream files (section 14).
13. **Mobile is built outside this repository**, on T3's mobile app (section 10).
14. **A release ships for every system; a QA build for two.** Releases cover macOS and Linux on both architectures and Windows on both, desktop and headless, tested or not, with best-effort support (owner, 2026-12-26). QA builds stay on macOS on Apple silicon and Linux on x86-64, the machines the owner tests on (section 9).
15. **Speed first.** Tests are written with each change and not run then. They run in bulk when a train of commits is promoted. Nothing between promotions stops forward progress (section 18).

## 2. The structural difference

|                            | Noli 0.1.2                                                       | This fork                                                                                      |
| -------------------------- | ---------------------------------------------------------------- | ---------------------------------------------------------------------------------------------- |
| Agent runtime              | One: Oh My Pi (OMP), through the `omp-noli` bridge               | Three vendor harnesses, each managed by Noli: Claude Code, Codex and Antigravity (section 5.6) |
| Between agent and provider | Noli Gateway (87k lines of Rust): every request is routed        | Nothing: the vendor agent talks to its vendor                                                  |
| Unit of routing            | One model request                                                | One turn (`run`) of one thread                                                                 |
| Account                    | Gateway `AccountRecord`; the vault holds the token               | Provider instance with its own home directory                                                  |
| Subscription access        | Official Claude Code and Codex clients, run as inference workers | The same official clients, run as the agent                                                    |

What follows from this:

- A thread's turn runs on one account and one model. An account cannot be swapped in the middle of a turn. Noli can retry one failed request on another account; the fork retries the turn.
- Noli's request-level schedules (`TakeTurns`, `Fastest` by time to first token, `LowestCost`) lose most of their meaning. Section 6.1 keeps the ones that work per turn.
- Per-role routing inside one agent (`smol`, `slow`) does not exist: a vendor agent chooses its own helper models.
- The usage ledger cannot be built from requests. T3 reads usage from transcripts and from each vendor's usage windows.

**Why not run the Rust gateway as a sidecar.** It is possible: point Claude Code and Codex at a local gateway by base URL, and let it route per request. The gateway would then call a second official client as its inference worker, so every request crosses two vendor clients. It also adds a Rust build and its signing to a TypeScript repository. Revisit only if turn-level switching proves too coarse in use.

## 3. Workstreams

| Id  | Workstream                                                                                              | Size | Needs                                                   | Section        |
| --- | ------------------------------------------------------------------------------------------------------- | ---- | ------------------------------------------------------- | -------------- |
| B   | Base: Noli identity, CI, tests, rules                                                                   | L    |                                                         | 5.1, 5.7, 14   |
| HS  | Harness set: remove every other driver; managed homes, settings and sign-in for three harnesses         | M    | B                                                       | 5.6            |
| P   | Systems: macOS on Apple silicon beside Linux on x86-64                                                  | M    | B                                                       | 9              |
| U   | Auto-update: Noli's updater on Electron, release signing and qualification, managed tools               | L    | B, P (signing)                                          | 8              |
| MR  | Mesh: roles, scopes, version handshake, less polling, SSH client; Mesh Core changes on their own branch | L    | B                                                       | 5.2            |
| MT  | Managed tools service                                                                                   | M    | B                                                       | 5.4            |
| FJ  | Fleet journal over Mesh                                                                                 | L    | MR                                                      | 5.5            |
| AC  | Accounts and multi-account switching                                                                    | L    | MT, HS                                                  | 6.1            |
| AR  | Account replication                                                                                     | L    | FJ, AC                                                  | 6.2            |
| FB  | Fallback routing                                                                                        | M    | AC                                                      | 6.3            |
| AE  | Auto effort                                                                                             | S    | JD                                                      | 6.4            |
| AM  | Auto model selection (removed 2026-12-22, section 6.5)                                                  | M    | AC, JD                                                  | 6.5            |
| PW  | Prewalk                                                                                                 | M    | FB (shares the handoff path); JD for the automatic kind | 6.6            |
| FG  | Forge on managed `gh` and `glab`                                                                        | L    | MT, AR                                                  | 7              |
| RA  | Radio                                                                                                   | S    | B                                                       | 11.1           |
| VO  | Voice input: local speech-to-text as in Noli; cloud engines optional                                    | S    | B                                                       | 11.2           |
| UA  | Upstream: take every stable release within two days, audit every merge, make each release cheaper       | M    | B                                                       | 14, UPSTREAM   |
| HL  | Headless and remote machines: server package, service, terminal enrolment, remote update                | L    | U                                                       | 8.4            |
| VC  | Managed-tool versions: newest release unless withdrawn, as in T3                                        | S    | MT                                                      | 5.4            |
| CS  | Credentials inside agent processes: threat model and environment scrubbing                              | M    | AC                                                      | 6.8            |
| JD  | Judge calls: fast small completions                                                                     | M    | AC                                                      | 6.7            |
| DL  | Delegation across providers; review and council                                                         | M    | FB                                                      | 6.9            |
| TR  | Thread references between machines, with authority the target machine issues                            | M    | MR, FJ                                                  | 12 item 7      |
| SK  | Skill installation and Noli's bundled skills                                                            | M    | B                                                       | 12 item 3      |
| US  | Usage, pricing and credit balances across the fleet                                                     | L    | FJ, AC                                                  | 12 item 5      |
| RN  | Renewal resume: a turn broken by its account's token renewal continues on the new token                 | M    | AR                                                      | 6.2            |
| FS  | Fleet settings: as many settings as possible shared, with per-machine targeting and local overrides     | M    | FJ                                                      | 17             |
| FR  | First run: one guided sequence for Mesh sign-in, provider client install and provider sign-in           | M    | MT, AC                                                  | 17             |
| RC  | Review and council roles enforced: read-only role children, Noli's role fallbacks, UI actions           | M    | DL                                                      | 12 item 4      |
| ES  | Editor and terminal on a paired machine: SSH alias hardening, consent, external terminal                | M    | MR                                                      | 5.2, 12 item 2 |
| LP  | Linux packages: Flatpak and a headless `.deb`, beside the AppImage and the server archive               | L    | HL, U                                                   | 12 item 8      |
| PR  | Machine presence: controller records, device kinds, last seen, a reason for "Offline"                   | M    | MR                                                      | 12 item 6      |
| LC  | Lowest cost schedule                                                                                    | S    | US                                                      | 6.3            |

## 4. Order of work

| Milestone         | Contents                                                                                                                                                                                                                    | Outcome                                                                                                                                                                                                                           |
| ----------------- | --------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- | --------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| M0                | B (including the Noli identity change), UA, HS (removal only), and spikes S1, S2, S4, S6, S9, S14 and S15 (section 15)                                                                                                      | The prototype under Noli's identity, on upstream's latest stable release, with the unsupported drivers gone, CI green, every merge audited and the risky assumptions tested                                                       |
| M1                | P, U, HL                                                                                                                                                                                                                    | A signed, self-updating desktop app on Linux x86-64 and Apple-silicon macOS that pairs over Mesh. Headless servers install as a service and update on request                                                                     |
| M2                | MR, MT, VC, FJ (policy domain only)                                                                                                                                                                                         | Paired machines share settings; tools install themselves, never at a version marked broken or unsupported                                                                                                                         |
| M3                | AC, AR, CS, HS (managed homes and settings)                                                                                                                                                                                 | Sign in once, in Noli; every paired machine can use the account; harness settings live in Noli; switch accounts by hand                                                                                                           |
| M4                | JD first, then FB, AE, AM, PW, DL                                                                                                                                                                                           | Turns move to another account or model by themselves; review and council run across providers                                                                                                                                     |
| M5                | FG                                                                                                                                                                                                                          | `gh` and `glab` work on every paired machine with no local login                                                                                                                                                                  |
| M6                | RN first, then RA, FR, TR, SK, US, FS. Decided by the owner, 2026-12-12: these must come over. FR moved up: a fresh install's Welcome page cannot set up any harness, because harness instances now come only from accounts | A token renewal no longer breaks a turn; Noli's radio, skills, cross-machine thread references and fleet usage are in the fork; settings follow the fleet with local overrides; a new user is guided from install to a first turn |
| M7                | Wave A: LC (with the role resolver), RC, ES, LP. Wave B: PR (shares ES's files). Decided by the owner, 2026-12-13: these are musts                                                                                          | Reviews and councils run read-only on other providers from a button; VS Code or a terminal opens on a paired machine; Flatpak and `.deb`; every machine list shows presence; Lowest cost is offered                               |
| ST                | Noli's style in upstream's UI. Decided by the owner, 2026-12-13: keep upstream's UI and when it shows things; swap in Noli's look. Motion follows Noli's optimizations (AGENTS.md, Taste)                                   | Evergruv is the default theme with a Day and night mode; the themable Noli logo heads the sidebar; spinners, task states, the running dot and the effort control use Noli's braille dots and meter; sub-agents use the ghost      |
| Any time after M0 | VO                                                                                                                                                                                                                          | Voice. Covered by upstream's local engine (owner question, 2026-12-13); Noli's multilingual default model is a one-line option, not taken unless asked                                                                            |

M1 comes before the feature work because every later milestone ships through the updater, and because macOS shapes the signing and packaging choices.

## 5. Foundations

### 5.1 Left over from the prototype (workstream B)

These are in REPORT.md and must be closed before the fork is more than a prototype:

- The product still carries T3's identity in its source. The build-time rename covers only what the user reads. Section 5.7 replaces it.
- Tests for removed features do not typecheck: server 374 errors, client-runtime 330, shared 20, desktop 17, contracts 14, web about 10. No test suite has been run.
- `scripts/build-desktop-artifact.ts` has 7 type errors and does not ship the Mesh helper.
- All of `.github/workflows/` was removed.
- Translations are keyed by a hash of the English text. Other locales are unchecked.
- The policy keys for Connect, telemetry and updates are inert. Section 8 reuses the updates key.
- Add Noli's rules to the fork's `AGENTS.md`: the 11 rules and review checklist in `noli:PERFORMANCE.md`, and the UI rule that the timeline is for reading and the message dock is for decisions. Every design below assumes them.

### 5.2 Mesh (workstream MR)

| Gap                                                               | Change                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                     | Where                                                                                                                                                                                                                                                                          |
| ----------------------------------------------------------------- | ------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------ | ------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------ |
| A paired controller gets terminals, files and loopback tunnelling | Give each controller a scope preset chosen at approval: full control, or chat only. A narrower preset is real only once the helper can refuse SSH for that grant (below)                                                                                                                                                                                                                                                                                                                                                                                                                   | `apps/server/src/mesh/MeshSessions.ts:15` (`MESH_CONTROLLER_SCOPES`); `apps/web/src/components/settings/MeshSettings.tsx`                                                                                                                                                      |
| No fleet-sync grant                                               | Send `role` with `pair_approve`. Mesh Core accepts `control` and `control_fleet_sync` and defaults to `control`. Offer it only for a requester this machine discovered as a server; phones never sync. Give the terminal command the same switch: `mesh approve <request> --fleet-sync`. Noli itself never sends `role` (`noli:crates/noli-mesh/src/lib.rs:113-126`): its `--fleet-sync` approves `control` and then allows the replica in its own allow-list, so the fork is the first caller of the role. A host refuses a controller it has not allowed and the controller's UI says so | `apps/server/src/mesh/Mesh.ts:174-175`, `apps/server/src/cli/mesh.ts`; `mesh-core:mesh/state.go:19-29`, `mesh-core:internal/desktop/control.go:29-31,120-125`; `noli:crates/noli-server/src/mesh.rs:334-357`                                                                   |
| No version check between machines                                 | Return protocol and build versions from `/api/mesh/session`; refuse with `client_update_required` or `server_update_required`                                                                                                                                                                                                                                                                                                                                                                                                                                                              | `apps/server/src/mesh/Mesh.ts:94-127`; pattern in `noli:crates/noli-client/src/protocol.rs:62-86` (`compatible`), `noli:crates/noli-wire/src/features.rs:595-626` (`UpdateRequired`, `select_version`)                                                                         |
| The client polls (2 s, 5 s, 20 s)                                 | Done: the server follows the helper's `status_wait` only while subscribed and pushes Mesh status over the WebSocket. Left: the desktop route follower in `platform.ts` still reopens each paired route about every 25 s (workstream PR moves it out of the upstream file and skips peers the helper reports offline)                                                                                                                                                                                                                                                                       | `apps/server/src/mesh/Mesh.ts`, `apps/web/src/mesh/state.ts`, `apps/web/src/connection/platform.ts`; `mesh-core:internal/desktop/control.go:100`                                                                                                                               |
| A controller learns of revocation on its next dial                | Close that controller's live sockets when the grant goes                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                   | `apps/server/src/mesh/MeshIngress.ts`                                                                                                                                                                                                                                          |
| Linked environments are loopback only                             | Point `PeerLinks` at a `MeshForward` port: store the peer's Mesh instance id on the link and resolve the port each time it is used (it changes on restart). Two more blocks: the ingress gate refuses `/mcp` and `/oauth/mcp/*` to a controller, and over the ingress only the `mesh:<controller>` session is admitted, so a link's MCP token is refused. Either authenticate links with the Mesh session or admit link sessions at both gates                                                                                                                                             | `apps/server/src/peer/PeerLinks.ts:173-193,467-473`; `apps/server/src/mesh/MeshForward.ts`; `apps/server/src/mesh/http.ts:32-53`; `apps/server/src/auth/EnvironmentAuth.ts:682-693`                                                                                            |
| No SSH client                                                     | Done (`05063998b7`): `mesh ssh-proxy`, managed aliases pinned from `ssh_info`, open in editor from the local server, chat-only refusal, prune on forget. Workstream ES hardens it: Noli's alias options, a per-home config with a lock, stable alias names, a ProxyCommand that survives AppImage restarts, consent before the first write to `~/.ssh/config`, and an external terminal                                                                                                                                                                                                    | `apps/server/src/cli/mesh.ts`, `apps/server/src/mesh/MeshSsh.ts`, `apps/server/src/mesh/http.ts`; `noli:crates/noli-server/src/ssh_proxy.rs`, `noli:crates/noli-client/src/ssh.rs`, `noli:crates/noli-client/src/pool.rs:365-400`, `noli:app/src-tauri/src/editors.rs:665-772` |

The helper's `status` already reports each controller's `role` (`mesh-core:mesh/state.go:31-40`, `mesh-core:mesh/helper.go:55`). The fork's status decoder does not read it yet.

Noli does **not** use the helper's separate context endpoint for replication. It uses the ordinary paired tunnel (`noli:crates/noli-mesh/src/lib.rs:216`). The context endpoint is for cross-machine context references (section 12, item 7).

**The helper already serves SSH.** Mesh Core's helper contains an SSH server and has no switch for it (`mesh-core:internal/desktop/host.go:23-25`, `mesh-core:mesh/network.go:186-189`). This was read from the 0.1.0 source and not exercised in the prototype.

- On Linux and macOS it gives any controller that holds an incoming grant a shell, SFTP, and forwarding to loopback ports and private sockets, as the helper's user (`mesh-core:internal/sshhost/ssh.go`, `ssh_session.go`, `ssh_forward.go`). It refuses to run as root. A Windows helper answers 501.
- Sign-in is the pairing itself. The user must be `noli`, and there are no SSH keys.
- The fork ships this helper, so the server half is present today. Nothing in the fork dials it.
- T3 never had this. Upstream's SSH environments ran the system `ssh` client against the remote host's own SSH server, and the prototype removed them.
- A pairing role narrower than "full control" is not real until Mesh Core can refuse SSH for a grant.

**Mesh Core changes** go on a dedicated branch of `noli-mesh-core`. Mesh Core is the owner's, and the owner's instruction is that any change the port needs is made there without asking. Noli 0.1.x keeps the 0.1.0 helper it pins. The two changes known today:

| Change                            | Where in Mesh Core                                                                                                                                                    | Why                              |
| --------------------------------- | --------------------------------------------------------------------------------------------------------------------------------------------------------------------- | -------------------------------- |
| A `status_wait` control operation | `internal/desktop/control.go:100`. The core already has `Node.WaitStatus` (`mesh/api.go:163`)                                                                         | Ends the fork's status polling   |
| A controller role without SSH     | The role set is closed and is part of the helper's IPC contract (`mesh/state.go:19-28`, `mesh/api.go:40-42`). The SSH gate is `sshRefusal` (`mesh/ssh_ingress.go:22`) | Makes a "chat only" pairing real |

Two more changes belong to systems this plan does not ship (section 9) and are not made: a Windows ARM target, and a helper that serves the Windows ingress pipe.

The fork pins the helper by release URL and manifest digest (`mesh/mesh-core.lock.json:2-3`, `mesh/stage-helper.ts:41`). The branch therefore has to publish tagged prereleases, and each change re-pins the lock.

### 5.3 Secret store

`apps/server/src/auth/ServerSecretStore.ts` writes files with mode 0600 in a 0700 directory. `apps/server/src/provider/ProviderCredentialStore.ts:12-16` already keeps managed Codex sign-ins there under `provider-auth-<sha256(driver, instanceId)>`. Use it as the vault for every account in this plan.

macOS and Linux honour these file modes. Windows does not, so there the directory gets an access list that names only the user (section 9).

### 5.4 Managed tools (workstream MT)

One service that installs and updates the binaries the server depends on. It is a TypeScript port of the rules in `noli:crates/noli-server/src/provider_cli_updates.rs` (1,659 lines) and `release_http.rs` (334 lines).

**Rules, from Noli unless marked:**

- Resolve a version, then fetch a digest from the publisher: npm `dist.integrity` (SHA-512) or a release checksum file (SHA-256).
- Downloads from npm follow no redirect, and a response whose final URL differs is refused, as Noli does (`provider_cli_updates.rs:598-607`). GitHub release assets need redirects: they follow `@noli/shared/updateFeed`'s host allowlist (fork rule). Verify the digest before anything is executed.
- Extract in-process. Refuse links. Cap entries (4,096), each file (1 GiB) and the total (2 GiB).
- Never run package lifecycle scripts.
- Run `--version` in an isolated home with a cleared environment.
- Rename into `releases/<version>-<id>/`, write `provenance.json`, then swap `active.json` atomically. Keep the active release and one previous; rollback swaps `active.json` back. Noli keeps no rollback for provider CLIs (its `retention::cleanup` deletes the previous release at the next install); this rule is the fork's, taken from OMP's (`managed_omp.rs:814-815`).
- Checks never install. Installing is a user action on an exact offer. The click names an offer id, a hash of the release's fields. A stale id is refused. If the recheck finds a different release, the new offer is published and nothing is installed (`provider_cli_updates.rs:112-131`).

**Layout:** `<base>/managed/<tool>/{releases/<version>-<id>/, active.json, install.lock}`. Noli's is `<data>/provider-clis/<key>/…`; the fork today uses `<base>/tools/codex/<ver>/` and `<base>/tools/antigravity-acp/…`, which this replaces.

**Tools:**

| Tool        | Source                                                                                                                                                                                                                                | Digest                               | Replaces                                                                                                                                                                                                                                                                           |
| ----------- | ------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- | ------------------------------------ | ---------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| Codex       | The GitHub release's `codex-package-<target>.tar.gz`, as the fork's installer does today: it carries `bin/codex-code-mode-host` and `codex-path/rg`, which the fork requires. Noli's npm platform package is not proven to carry them | `codex-package_SHA256SUMS` (SHA-256) | `apps/server/src/provider/CodexInstallation.ts:42-43,76-119,323-348`                                                                                                                                                                                                               |
| Claude Code | npm platform package                                                                                                                                                                                                                  | npm SHA-512                          | `apps/server/src/provider/Drivers/ClaudeMaintenance.ts:103`                                                                                                                                                                                                                        |
| Antigravity | Google's updater manifest, `<updater>/manifests/<platform>.json`, which names `{version, url, sha512}`; the payload is a `.tar.gz` holding one `antigravity` executable, or an `.exe` on Windows                                      | SHA-512 from the manifest            | T3's own install step, which also checks a SHA-512 (`apps/server/src/provider/AntigravityInstallation.ts:1163-1219`). Noli's rules for the manifest and archive are in `agy:provider_cli_updates/antigravity.rs` (`.noli-prototype/reference/antigravity/`; not on `noli/staging`) |
| `gh`        | GitHub release of `cli/cli`                                                                                                                                                                                                           | Release checksum file `[INFERENCE]`  | Bare `gh` on `PATH`                                                                                                                                                                                                                                                                |
| `glab`      | Release of `gitlab-org/cli`                                                                                                                                                                                                           | Release checksum file `[INFERENCE]`  | Bare `glab` on `PATH`                                                                                                                                                                                                                                                              |
| `noli-mesh` | Pinned at build time by `mesh/mesh-core.lock.json`                                                                                                                                                                                    | SHA-256 and size per target          | Stays bundled; updates with the app                                                                                                                                                                                                                                                |

T3's maintenance code (`apps/server/src/provider/providerMaintenanceRunner.ts:58,70`, `packages/provider-core/src/server/maintenanceResolver.ts:134`, `ProviderLatestVersions.ts:21`) already checks and updates vendor CLIs, and reaches npm, `releases.openai.com` and `downloads.claude.ai` to do it. Make the managed service the installer, and make each driver resolve its binary from the active managed release. There is no user-set binary (section 5.6).

Noli's Gateway notes say managed client upgrades must be coordinated across the fleet, because a credential written by a newer client may not load in an older one. Show version skew in Settings and offer "Update all machines".

**Client versions (workstream VC).** The owner removed the ceiling on 2026-12-21: these clients release more than once a day, and one person cannot qualify each release. The managed service follows T3.

- A release is offered unless the fork's table (`apps/server/src/managedTools/tool-compatibility.json`) or, for the provider CLIs, upstream's bundled model manifest (`apps/server/src/provider/ModelManifest.ts`) rates it `broken` or `unsupported`. Releases those tables rate `graceful`, `unknown` or not at all are offered, as T3 offers them. Only plain `X.Y.Z` versions are offered.
- The fork's table holds floors and withdrawals, not ceilings: OpenCode's `<2.0.18` floor, and a `broken` range for any release found to break the fork's adapter. Withdrawing a release is the one manual step, done when a release breaks. The tool table only withholds the offer; an installed copy keeps running unless upstream's manifest also rates it `broken`.
- An npm source offers the newest offerable version at or below the package's `latest` dist-tag, so another channel's build (Claude Code's `next`) is never offered. glab lists its recent releases and falls back the same way. Codex and gh read GitHub's `releases/latest`, and Antigravity Google's manifest; when that release is withheld they offer nothing.
- The profile CLIs (origin, cafe, gt) have no feed that names a latest release, so the table pins each to one version.
- **Tools never update by themselves** (owner, 2026-12-22). Noli checks automatically and shows a notice outside Settings that names the tool; the user clicks it to update, or ignores it, as with the app's own update. The same notice covers paired machines, their tools and their Noli, updated with a click from the machine the user is on, and it appears only where the user has permission to do it. Do not add or propose automatic tool updates, opt-in ones included, and drop upstream's (`ProviderAutoUpdate`, `autoUpdateProviders`) at every sync.
- Accepted: a release that breaks the adapter is offered until it is marked `broken`; a click is more often answered with a newer offer; "Update all machines" can reinstall a release a machine rolled back from.

### 5.5 Fleet journal (workstream FJ)

Replication of state between paired machines. Port the design of `noli:crates/noli-gateway/src/replica/` and `secrets_sync/`, not the code: `noli:crates/noli-server/src/gateway/replica.rs` is 5,940 lines that mix replication with capability probing, telemetry, icons and forge renewal.

**No interoperation with Noli 0.1.x, and no importer.** The fork signs with its own protocol tag. The owner is the only one with existing installs and will do clean installs. Nothing migrates: each machine is installed fresh, paired again and signed in once.

**Transport.** Each machine dials every server it is paired to (outgoing) over the existing Mesh route and calls one new ingress-only route, `POST /api/mesh/replica`. The call carries an envelope each way, so one dial replicates in both directions. The route requires a Mesh session whose controller holds `control_fleet_sync`. The ingress gate in `apps/server/src/mesh/http.ts` must admit it for those sessions only.

**Journal** (keep these properties):

| Property                                                                                                                                                                                                                       | Noli source                                                                                                                          |
| ------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------ | ------------------------------------------------------------------------------------------------------------------------------------ |
| `Operation{id{author, seq}, group, domain, key, payload, context, signature}`; Ed25519 over a tagged tuple; each author's chain has no gaps                                                                                    | `replica/ops.rs:30,44`                                                                                                               |
| `Envelope{protocol, group, sender, frontier, authors, operations, more}`; at most 256 operations or 1 MiB per domain                                                                                                           | `replica/exchange.rs:12,13,21,75`                                                                                                    |
| A different operation at an existing id is equivocation and is refused; operations from unauthorised authors are kept apart                                                                                                    | `replica/journal.rs:312`                                                                                                             |
| The projection and the receipt are written in one SQLite transaction                                                                                                                                                           | `replica/journal.rs:418`                                                                                                             |
| A machine that lost its journal does not sign until peers echo its own operations back                                                                                                                                         | `replica/journal.rs:153`                                                                                                             |
| Grants per peer and per domain; only a local admin changes them, never a Mesh caller                                                                                                                                           | `replica/domains.rs:13,43,131`; `noli:crates/noli-server/src/gateway/rpc_fleet.rs:34`                                                |
| Policy conflicts stay visible; they are not resolved by last writer                                                                                                                                                            | `policy/settings.rs:370`                                                                                                             |
| Version 1 codecs refuse unknown fields. A new policy field is written only after every peer answers a capability probe. A machine that receives an unknown, well-formed policy field keeps and forwards it without applying it | `noli:crates/noli-server/src/gateway/replica.rs:425,2443-2445,5513`; `policy/settings.rs:17,20,47,354`; `policy/replicate.rs:44,106` |

**Domains in the fork:** `policy` (routing policy and shared settings), `accounts` (metadata), `secrets` (sealed credentials and the refresh lease), and later `usage` and `skills`.

**New files:** `apps/server/src/fleet/{FleetIdentity,FleetJournal,FleetExchange,FleetPeers,FleetSecrets,FleetSync,http}.ts`.

**Implementation notes:**

- Ed25519, X25519, ChaCha20-Poly1305 and HKDF-SHA256 are all in `node:crypto`. No new dependency.
- Noli signs "the JSON of a tuple". Define canonical JSON (key order, number form, no whitespace) in one function and test it with fixed vectors.
- Put the journal in its own SQLite file with its own migrations. Upstream numbers its migrations in `apps/server/src/persistence/Migrations`, and fork migrations there will collide.
- One writer, a read-only reader pool, and work proportional to new operations (Noli rules 5 and 7).
- Wake the sync worker on local change and on a long-poll from peers. Noli's fallback poll is 300 s.

**Never leaves the machine:** signing and sealing private keys, plaintext credentials, accounts marked "This machine only", proxy and header rules, paths, replica approvals and domain grants. The one exception is each machine's `fleet.members` statement: the public keys and names of the machines it pairs with and which domains it shares with each, so sharing passes on (section 16, 2026-12-14). No grant is changed by another machine's statement.

### 5.6 Supported harnesses (workstream HS)

**Direction, set by the owner on 2026-12-11, revised 2026-12-12.** The fork offers a fixed list of qualified agent harnesses, and only as managed ones: Noli installs the client, owns its home and settings, and supplies its sign-in. The list is Claude Code, Codex, Antigravity and OpenCode, the harness for custom endpoints. Every other driver upstream ships is restored verbatim, so upstream merges stay clean, and kept unreachable by one fork-owned allowlist applied where drivers register (server `BUILT_IN_DRIVERS`, client `providerClients`). A driver upstream adds later is hidden until it is added to the allowlist. More harnesses join the list as Noli grows and qualifies them. OMP is not added.

**Only what is qualified is offered.** The owner holds subscriptions for Claude Code, Codex and Antigravity; those are qualified against real accounts and offered, and OpenCode joins them as the custom-endpoint harness. A harness nobody has qualified stays in the code, unreachable, rather than shipping untested.

**How the allowlist is applied.** `QUALIFIED_DRIVERS` in `packages/contracts/src/qualifiedDrivers.ts` filters the server registries (`BUILT_IN_DRIVERS`, `BUILT_IN_USAGE_DRIVERS`), the client registry (`makeQualifiedProviderClientRegistry`), the session-history scanner and the ACP registry catalog, which refuses search, install and uninstall. Unqualified driver packages are not edited: provider-core keeps upstream's API for them (`environment`, an optional `judge`, `enableProviderUpdateChecks`, `agentFeedback`) as inert fields. Their upstream suites assert behaviour Noli changed on purpose (failure reasons, update checks, the feedback tool), so a promotion typechecks and lints those packages but skips their tests (`.noli-prototype/checks/unqualified-suites.mjs`); a package's suite returns when its driver is qualified, and its failures are fixed then.

**The test.** A harness is supported when all of these hold:

1. It has one vendor sign-in, and the vendor's own client performs it. A subscription is the normal case.
2. Noli can install and verify the client (section 5.4).
3. The client runs in a home Noli owns and reads nothing from the user's own home.
4. The credential can be taken out of that home into the vault, handed back at launch by file or environment, and refreshed by one machine (sections 6.1 and 6.2). No OS keyring.

**T3's drivers against the test** (`apps/server/src/provider/builtInDrivers.ts:31-42`):

| Driver        | Product                     | Sign-in and credential seam                                                                                                       | Verdict                                                                                                                                                                 |
| ------------- | --------------------------- | --------------------------------------------------------------------------------------------------------------------------------- | ----------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| `claudeAgent` | Claude Code                 | Claude sign-in; `CLAUDE_CONFIG_DIR`, `CLAUDE_CODE_OAUTH_TOKEN`                                                                    | Keep. Noli has export, import and refresh for it                                                                                                                        |
| `codex`       | Codex                       | ChatGPT sign-in; `auth.json` in a shadow home                                                                                     | Keep. Noli has export, import and refresh for it                                                                                                                        |
| `antigravity` | Antigravity                 | Google account through the client's own sign-in; a private profile per account                                                    | Keep. Noli has sign-in, export, import and refresh for it on an unpushed branch, run against a real account (below). Spike S9 is reduced to what that run did not cover |
| `cursor`      | Grok Build                  | The client's sign-in creates an API key; `CURSOR_API_KEY`; `CURSOR_CONFIG_DIR`                                                    | Hidden. Passes the test on paper, but there is no subscription to qualify it with                                                                                       |
| `muse`        | Muse Code                   | `muse login` on the host; `META_API_KEY`                                                                                          | Hidden, for the same reason                                                                                                                                             |
| `kiro`        | Kiro                        | `kiro-cli login`; `KIRO_API_KEY`                                                                                                  | Hidden, for the same reason                                                                                                                                             |
| `fx`          | fx                          | One sign-in per backend, including a Codex and a Grok subscription (`packages/provider-fx/src/server/status.ts:54-58`); `FX_HOME` | Hidden, for the same reason                                                                                                                                             |
| `opencode`    | OpenCode                    | Its own `auth.json` covering many providers                                                                                       | Qualified (2026-12-13) as the custom-endpoint harness: one OpenAI-compatible endpoint per account, with Noli generating its provider config                             |
| `pi`          | Pi                          | The user's own provider keys                                                                                                      | Hidden. The user brings the providers, so there is no single sign-in to manage                                                                                          |
| `acpRegistry` | Any ACP agent the user adds | The agent's own                                                                                                                   | Hidden; its catalog refuses search and install                                                                                                                          |
| (none)        | OMP                         |                                                                                                                                   | Not added                                                                                                                                                               |

Noli's `staging` reaches subscriptions only through Claude Code and Codex (`noli:docs/gateway/inventory.md:8-11`); its Gemini and xAI support is metered API keys. Antigravity is the exception described next. So all three shipped harnesses have sign-in code in Noli to port from.

**Bringing a hidden harness forward** is cheap by design. Upstream keeps maintaining these drivers, and each stable release arrives already renamed (section 14). To qualify one: add its driver to `QUALIFIED_DRIVERS`, run its sign-in spike against a real account, add it to the tools and accounts tables, and fix what its own suite reports once that suite runs again. Nothing else in this plan depends on the list being three.

**Antigravity sign-in already exists in Noli.** It is on branch `noli/a188f49abd4f`, commit `c04397e`: 12 commits on top of `staging`, never pushed. `agy:` below means a path at that commit. The work added Antigravity to Noli's gateway as a third official client; the thread that did it stopped when this fork was chosen. The files that matter are copied into this repository, with a bundle that restores the whole branch: `.noli-prototype/reference/antigravity/`, described by its `SOURCE.md`.

| Piece             | How it works                                                                                                                                                                                                                                                                                                                               | Source                                                                        |
| ----------------- | ------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------ | ----------------------------------------------------------------------------- |
| Profile           | A private `HOME`. Every ambient `GEMINI_*`, `GOOGLE_*`, `GCLOUD_*`, `CLOUDSDK_*`, `VERTEX*`, `AGY_*`, `ANTIGRAVITY_*` and `DBUS_*` variable is removed. `AGY_CLI_FORCE_FILE_TOKEN_STORAGE=1` keeps the sign-in in a file and out of the OS keyring. `AGY_CLI_DISABLE_AUTO_UPDATE=true` (the literal word) stops the client updating itself | `agy:crates/noli-gateway/src/provider/native_cli/antigravity.mjs:185-198`     |
| Token file        | `<home>/.gemini/antigravity-cli/antigravity-oauth-token`: JSON with `token{access_token, refresh_token, expiry}` and `id_token_email`                                                                                                                                                                                                      | `antigravity.mjs:499-501,624-631`                                             |
| Sign-in           | `antigravity login --no-browser` prints a Google link; the user opens it and pastes the code back. The client owns the exchange. The code prompt closes after 5 minutes. It works for a machine with no browser                                                                                                                            | `antigravity.mjs:1163-1226`                                                   |
| Account check     | After sign-in, `antigravity usage --json` must succeed. A new Google account can fail an eligibility check; the client prints a Google verification link, which the same sign-in shows, and the check repeats until 9 minutes after the sign-in began                                                                                      | `antigravity.mjs:676-700,1193-1207`                                           |
| Identity and plan | Email from the token file. Plan from the client's ACP `session/new` reply                                                                                                                                                                                                                                                                  | `antigravity.mjs:700-745`                                                     |
| Export and import | The token file's JSON is the credential, format `antigravity`. Import writes the file and drops `refresh_token` unless this machine owns refresh                                                                                                                                                                                           | `antigravity.mjs:1255-1275`; `agy:crates/noli-gateway/src/auth/native.rs`     |
| Access only       | A profile with no refresh token refuses to start a request within 30 s of expiry and asks the refresh owner                                                                                                                                                                                                                                | `antigravity.mjs:632-637`                                                     |
| Refresh           | The client renews only a token it believes has expired, and only when a request needs one. So the owner rewrites the file's `expiry` into the past, runs `usage --json`, and checks that the access token changed. If it did not, the old file is put back                                                                                 | `antigravity.mjs:1227-1254`                                                   |
| Quota             | `antigravity usage --json` reports groups: `gemini-5h` and `gemini-weekly` gate Gemini models, `3p-5h` and `3p-weekly` gate every other model                                                                                                                                                                                              | `antigravity.mjs:485-493,686-699`; `agy:docs/gateway/inventory.md:281` onward |

What was run against a real account (client 1.5.28 and 1.5.29, a Google AI Pro plan), according to that thread's own reports:

| Checked                                                                                    | Result                                                                               |
| ------------------------------------------------------------------------------------------ | ------------------------------------------------------------------------------------ |
| Sign-in through the worker, and again through a release build of the server with its vault | Completed; the account was stored with its plan and five models                      |
| A profile holding the access token only                                                    | Inference worked                                                                     |
| Renewal, twice                                                                             | A new access token each time, valid for 60 minutes. The refresh token did not change |
| Credentials carried to a second machine                                                    | Not run. There was no Mesh test for them                                             |
| Sign-in from the app's own screen                                                          | Not run                                                                              |

What does not carry over: the model-call gate, the loopback tool server, the history replay and Noli's own system prompt for these models. They exist because Noli ran OMP as the agent and used the client only for inference. In the fork the client is the agent.

What the fork should take from it:

- **Use Noli's profile method in T3's driver.** T3 signs in with `agy acp --login` and pretends to be an SSH session so the client avoids the keyring, because the switch it sets, `AGY_ACP_FORCE_FILE_STORAGE`, is ignored by the 1.5 client (`apps/server/src/provider/antigravityAuthSupport.ts:226-232`). Noli's private `HOME` with `AGY_CLI_FORCE_FILE_TOKEN_STORAGE=1` did the same job on a real account without the pretence.
- **Google does not rotate the refresh token.** Two machines holding it do not invalidate each other, so the refresh lease is here for containment, not correctness. The cost is on the other side: a machine removed from the fleet keeps a working refresh token, so removing one means signing the account in again. Noli marks the account `credential_replacement_required` (`agy:crates/noli-gateway/src/auth/refresh.rs`).
- **Tokens last one hour.** In Noli each renewal retired the worker and forced a slow history replay. In the fork the conversation lives in the client's own profile, so a relaunch between turns resumes natively. Renew before a turn starts when little time is left.
- **A 429 from Google is not always a spent quota.** On 2026-12-11 Google answered `RESOURCE_EXHAUSTED` to requests whose system prompt contained certain passages of OMP's prompt, on an account with almost unused quota (`agy:docs/gateway/antigravity-prompt.md`). T3 appends its own instructions to this client's system prompt, and prewalk will add more. Before the fallback router cools an Antigravity account on a 429, read `usage --json` for the group that meters the failed model (`gemini-*` for Gemini, `3p-*` for the rest). If that group has quota left, report a refused prompt, not a limit. Google stops a group short of 100% used (`gemini-weekly` read 99.58% while agy showed its quota message), so a group at 95% or more counts as spent, and the limit cools only the failed model on that account. A read with no group for the model cannot tell and keeps the limit (#311). Exception (owner, 2026-12-16, #282): agy's own "Individual quota reached … Resets in <duration>" is a spent group and skips the read.
- **The client drops tool definitions past about 22,000 tokens without saying so** (`agy:docs/gateway/inventory.md`, "Known gaps"). T3 gives the client its MCP tools, so a large tool set can lose tools silently.
- **These are client internals, not documented interfaces:** the token file's path and format and the `AGY_CLI_*` switches. Any release can change them; one that does is marked `broken` in the tool table (section 5.4).
- **Terms.** Noli's notes record that Google's terms restrict this use, and that the owner accepted that for their own accounts, which is not Google's permission (`agy:docs/gateway/inventory.md:283-287`). That carries over unchanged.

**How the fork adopts it.** The copied worker is plain JavaScript on Node built-ins, and its 24 tests pass from the reference directory. Port its sign-in half into the account service of section 6.1 and carry its four sign-in tests along.

| Step          | Change in the fork                                                                                                                                                                                                                                                                                   | Taken from                                          |
| ------------- | ---------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- | --------------------------------------------------- |
| Profile       | `antigravityEnvironment` (`apps/server/src/provider/antigravityAuthSupport.ts:200-240`): a private `HOME`, the ambient Google variables removed, `AGY_CLI_FORCE_FILE_TOKEN_STORAGE=1`. Drop the SSH pretence. Drop `GEMINI_HOME` if spike S9 shows the client's ACP server reads the same token file | `nativeEnv`, lines 185-198                          |
| Sign-in       | `codeLogin` (`apps/server/src/provider/Drivers/AntigravityDriver.ts:819-860`) runs `login --no-browser`. T3's screen for the Google link and the pasted code stays                                                                                                                                   | `login`, `loginInput`, lines 1163-1226              |
| After sign-in | Run the quota read and show Google's verification link if it asks for one. Read the token file into the vault, then delete it from the sign-in profile                                                                                                                                               | `usage`, `credentials`, lines 676-699 and 1255-1260 |
| Launch        | Write the token file, without its refresh token, into the session's profile                                                                                                                                                                                                                          | `importCredentials`, lines 1261-1275                |
| Refresh       | The lease holder keeps its own profile: mark the token expired, run the quota read, confirm the access token changed                                                                                                                                                                                 | `refresh`, lines 1227-1254                          |
| Quota         | Map the four groups onto T3's usage windows (`apps/server/src/provider/Drivers/AntigravityUsage.ts`)                                                                                                                                                                                                 | `quotaGroups`, lines 485-493                        |

T3's driver also offers an API key and two Google Cloud sign-ins for this client (`packages/contracts/src/settings.ts:909-952`). The API key becomes an API-key account. The two Cloud methods are left out of the first version.

**What "managed" changes in the fork.**

- **No user-set paths.** The `binaryPath`, `homePath`, `shadowHomePath` and per-instance environment options are removed entirely, from the UI and from the settings schema (`packages/contracts/src/settings.ts:767-785,850,981`, and each provider package's `settings.ts`). `settings.providerInstances` stops being edited by the user; instances come from accounts (section 6.1).
- **Settings move to Noli.** Noli writes each managed home, so whatever a user would have set in `~/.claude` or `~/.codex` needs a place in Noli: instructions, MCP servers, skills, permission mode and default model. T3 already writes MCP servers into each harness (`apps/server/src/mcp/AgentMcpServers.ts:66`) and reads skills per driver (`apps/server/src/provider/Drivers/ClaudeSkills.ts`, `AntigravitySkills.ts`). These settings replicate in the `policy` domain (section 5.5), with per-machine overrides.
- **No import.** A managed home starts empty. Nothing is read from an existing `~/.claude`, `~/.codex` or any other user home, and the user signs in through Noli.
- **Defaults Noli sets in every managed home:** the client's own updater off and its telemetry off. Where the client allows it, its retries are left to Noli. Noli does this for Claude Code today with `DISABLE_AUTOUPDATER=1` and `CLAUDE_CODE_MAX_RETRIES=0`.

**Hidden, not removed (revised 2026-12-12).** M0 deleted these packages; the owner then chose to keep them as upstream ships them, so the renamed base carries them again and the allowlist above hides them. Their sizes, for scale:

| Hidden                                                                                                        | Non-test lines |
| ------------------------------------------------------------------------------------------------------------- | -------------- |
| `packages/provider-opencode` (next to be qualified)                                                           | 18.0k          |
| `packages/provider-cursor` (Grok Build)                                                                       | 11.4k          |
| `packages/provider-pi`                                                                                        | 8.1k           |
| `packages/provider-acp-registry` and its settings UI (`AcpRegistrySearchStep`, `AcpSessionManagementSection`) | 7.4k           |
| `packages/provider-muse`                                                                                      | 4.8k           |
| `packages/provider-fx`                                                                                        | 1.8k           |
| `packages/provider-kiro`                                                                                      | 1.5k           |

- Keep `packages/provider-acp`. Antigravity runs over it.
- Done in M0: the dev replay provider (`devReplay`), the scenarios and the prototype's local ACP test agent run on a test-only driver, `localAcp`, in `packages/provider-testing/src/localAcp/`. The server builds its instances only on a dev server or with `NOLI_TEST_DRIVERS=1`, and Settings offers it only when the server reports `testDrivers`. The ACP Registry's generic session management (list, import, delete ACP sessions) survives under the names `AcpSessions` and `server.*AcpSession*`, for `localAcp`, beside upstream's restored ACP Registry methods.
- Upstream edits to the hidden packages now merge cleanly, since the fork never edits them.

### 5.7 Noli identity (workstream B)

**Decided by the owner.** There is no T3 identity anywhere in the product, and credit appears only where it is required. Where a naming choice comes up, it becomes Noli's without asking.

**What is there today**, in tracked files outside `docs/` and tests. The counts include `apps/mobile` and `apps/mobile-nitro`, which leave this repository (section 10).

| Identity                                 | Hits  | Files                                  | Becomes              |
| ---------------------------------------- | ----- | -------------------------------------- | -------------------- |
| Product name "T3 Code"                   | 4,251 | 539                                    | Noli                 |
| Package scope `@t3tools/`                | 9,422 | 3,501                                  | `@noli/`             |
| Environment prefix `T3CODE_`             | 464   | 120                                    | `NOLI_`              |
| Home directory `~/.t3`                   | 148   | 49                                     | `~/.noli`            |
| `x-t3-` headers and `t3_` identifiers    | 1,218 | 186                                    | `x-noli-`, `noli_`   |
| Names with a `t3-` prefix                | 1,598 | 526                                    | `noli-`              |
| Hosts `t3.codes`, `t3.gg`, `t3tools.com` | 132   | 75                                     | Removed, or Noli's   |
| `/.well-known/t3/`                       | 19    | 16                                     | `/.well-known/noli/` |
| URL scheme `t3code://`                   | 7     | 7                                      | `noli://`            |
| Wordmark and mark components             | 20    | 11                                     | Noli's mark          |
| Desktop app id `com.t3tools.t3code`      |       | `scripts/build-desktop-artifact.ts:60` | `codes.noli`         |
| CLI command `t3`                         |       |                                        | `noli`               |

**How.** One script, `scripts/rebrand.ts`, driven by one mapping table, `scripts/lib/rebrand-table.ts`: the paths every renamed tree loses (everything the fork removed, so a removed path never conflicts in a merge), the files that keep upstream's text (licences, `patches/` and vendored tarballs, which pnpm pins by hash), and the ordered content rules, which also rename paths. The same input tree always gives the same output tree. It replaces the build-time rename (`scripts/lib/product-name.ts`), which is deleted. T3's artwork is not deleted by the script: the fork replaced the pictures once, at the same paths, so `assets/` and the two mark components keep their places. `scripts/check-identity.ts` is the check: a source file names T3 when the script would still change it.

**Why a script and not a one-time edit.** A hand-made rename across 3,501 files would conflict with every upstream release. Section 14 runs the script on each upstream release before merging it, so the rename never meets itself in a merge.

**What the rename forces:**

- Translations are keyed by a hash of the English text, so every renamed string gets a new key. The script runs `gt generate` and carries each old translation, renamed, to its new key, so no locale loses a translation.
- `apps/desktop/src/app/DesktopUserData.ts` and `DesktopLegacyLocalStorage.ts` migrate a T3 user's data, which is why the build-time rename skipped them. There are no T3 installs to migrate. Delete that code.
- `~/.noli` and `codes.noli` are what Noli 0.1.x uses. The owner clean-installs, so nothing is migrated. The app must still refuse to start on a data directory written by Noli 0.1.x and say so; it must not open or overwrite it.
- Agents see the name too: the MCP server and its tool descriptions name the product.
- The lint plugin `oxlint-plugin-t3code` and its `t3code/` rule names are renamed with everything else.

**Credit that stays, because it is required:**

- `LICENSE` keeps T3 Tools' copyright line and the MIT text, with Noli's copyright line added. The MIT licence requires that notice in every copy.
- The licences panel and the third-party notices list T3 Code under MIT with the same notice.
- `README` and a `NOTICE` file carry one factual sentence: Noli is based on the MIT-licensed source of T3 Code, is unofficial, and is not affiliated with T3 Tools, Inc. T3's trademark policy allows that plain-text statement and requires the word "unofficial" wherever its name appears.

Nothing else names T3: not the UI, the installers, the CLI, package names, protocol names or the documentation.

**A check that keeps it so.** CI searches the source and the built app for T3 identity and fails on anything outside those three places.

## 6. Provider accounts and routing

### 6.1 Accounts and multi-account switching (workstream AC)

**What T3 has.** Settings map `providerInstances[id]` to `{driver, environment, config}` (`packages/contracts/src/settings.ts:1657`). A thread stores `ModelSelection{instanceId, model, options}` (`packages/contracts/src/modelSelection.ts:9-23`). The user can already add several Codex accounts (`AddCodexAccountDialog`) and switch a thread between instances. Whether the native session resumes depends on the continuation key:

| Driver | Key                                                                                     | Result                                                                          |
| ------ | --------------------------------------------------------------------------------------- | ------------------------------------------------------------------------------- |
| Codex  | `codex:home:<sharedHome>` (`apps/server/src/provider/Drivers/CodexHomeLayout.ts:68,77`) | Accounts that share `homePath` and differ in `shadowHomePath` resume each other |
| Claude | `claude:home:<realpath>` (`apps/server/src/provider/Drivers/ClaudeHome.ts:154`)         | Only instances on the same home resume each other                               |
| Others | `<driver>:instance:<id>` (`packages/provider-core/src/server/driver.ts:113`)            | Never                                                                           |

**What is missing.** An account as a thing separate from instance config; pools of interchangeable accounts; a rule for picking one; picking one automatically.

**Design.**

- **Account record:** `{id, kind, label, identity{email, plan, host, login}, state: ready | needs_sign_in | disabled | withdrawn, scope: fleet | this_machine, enabled, order, weight, credentialGeneration}`. `kind` is `claude`, `codex`, `antigravity`, an API key for one of those harnesses, `github` or `gitlab` (section 7). An Anthropic API key may carry a workspace id (`noli:crates/noli-gateway/src/provider/mod.rs:96,183`). The id is the same on every machine.
- **Projection to instances.** `apps/server/src/provider/ProviderInstanceRegistry.ts:36` builds one instance per ready account. `settings.providerInstances` is no longer a source (section 5.6). The instance id derives from the account id, so a thread's selection means the same account on every machine.
- **Homes.** One managed home per driver, shared by all its accounts, so any account can resume any session:
  - Codex: shared `homePath`, and a `shadowHomePath` per account holding only `auth.json`. This is T3's existing layout (`settings.ts:767-785`).
  - Claude: one managed `CLAUDE_CONFIG_DIR`, and the account's access token in `CLAUDE_CODE_OAUTH_TOKEN`. Noli launches Claude Code this way (`noli:crates/noli-gateway/src/provider/native_cli/claude.mjs:493,505`). It also avoids the macOS Keychain entry that Claude Code names after the directory path (`ClaudeHome.ts:162`). Spike S1.
  - Antigravity: one private `HOME` per account, as Noli's branch does (section 5.6). Sessions get the token file without its refresh token. Whether two accounts can share one conversation store is unknown.
- **Sign-in.** Keep T3's sign-in screens (`ProviderAuthenticationSection`, `ProviderAuthTerminal`, `ChatGptConnectionButton`). After a sign-in, export the vendor credential into the vault and remove it from the home. The native formats and the export, import and refresh calls are in `noli:crates/noli-gateway/src/auth/native.rs` (177 lines) and the `credentials`, `importCredentials` and `refresh` methods of `native_cli/{worker,claude,codex}.mjs`. Those scripts are plain JavaScript; drop their `infer` path.
- **Launch with access only.** A session gets the access token without the refresh token (`allowRefresh:false` in `noli:native_cli/host.rs:293-301`). Only the refresher rotates tokens (section 6.2). Without this, two sessions holding the same refresh token invalidate each other.
- **Account router.** New `apps/server/src/accounts/AccountRouter.ts`, a port of `noli:crates/noli-gateway/src/router/modes.rs` (164 lines) and `cooldown.rs` (346 lines):
  1. Drop accounts that are disabled, cooling down, or out of quota for this model (`packages/shared/src/usageLimits.ts:27`, `exhaustedUsageWindow`).
  2. Subscriptions lead in every schedule. API keys are a failover tier, used only when every subscription for the model is limited, cooling down or busy, and only if `apiKeyFallback` is on (`router/modes.rs:35-47`, `policy/model.rs:323-328`).
  3. If the thread's last account is still eligible and in the leading tier, keep it. This preserves native resume and the provider's prompt cache. A thread that fell to an API key returns to a subscription as soon as one can serve (`router/engine.rs:556-568`).
  4. Otherwise pick by schedule, within the tier.

| Schedule                    | Per turn                                                                            | Ship                                                    |
| --------------------------- | ----------------------------------------------------------------------------------- | ------------------------------------------------------- |
| Your order                  | Lowest `order` first                                                                | First                                                   |
| One at a time               | Drain one account before the next                                                   | First                                                   |
| Balanced                    | Weighted by weight and headroom                                                     | First                                                   |
| Expiring soonest            | Account whose allowance resets soonest                                              | First                                                   |
| Save for later, Lowest cost | Plans under pace first; Lowest cost then uses one API key at a time, cheapest first | First (Save for later shipped in US; Lowest cost in LC) |
| Take turns, Fastest         | Tuned for requests, not turns                                                       | Not planned                                             |

Noli still accepts "Subscriptions first" so that stored policies decode. It now behaves as Balanced (`policy/model.rs:76-78`); the fork does not need it.

Cooldowns, from `noli:router/cooldown.rs:313`: rate limited, exponential from 1 s to 30 min; quota exhausted, until the reported reset; auth or forbidden, 30 min; not found, 12 h; overloaded or transient, 60 s.

Two rules from recent Noli fixes belong in the first version:

- A Claude rejection that names a weekly model bucket (`seven_day_opus`, `seven_day_sonnet`, `seven_day_overage_included`) cools only that model on that account. An organisation pause cools the whole account (`native_cli/host.rs:813-822`).
- A model served by several accounts offers only the effort levels every one of them encodes the same way (`noli:crates/noli-gateway/src/catalog/list.rs:367,600`).

- **Where it runs.** `Orchestrator.dispatchMessage` sets `modelSelection = command.modelSelection ?? projection.thread.modelSelection` at `apps/server/src/orchestration-v2/Orchestrator.ts:8034`. Insert one resolver call there. It returns a concrete selection and the reasons; the run records both in `run.created` (`:8820`). Sections 6.3 to 6.6 extend the same resolver. Keep its logic outside `Orchestrator.ts`, which is 18,891 lines and where upstream changes most.
- **Thread setting.** A thread can pin an account or choose "any account" for a provider. Represent "any" as one virtual instance per driver that the resolver maps to a real one.

**UI.** Settings → Providers lists accounts with state, plan, usage windows, order, weight, enabled and "This machine only". The composer shows the account a turn used. A switch appears in the timeline as a read-only row next to T3's `modelSwitch` divider (`apps/server/src/orchestration-v2/modelSwitch.ts:38`).

**Not the same thing:** `LoadBalancingSettings` balances new threads across _machines_. `apps/server/src/provider/CodexChatGptHandoff.ts` moves one ChatGPT sign-in between environments; replication replaces it.

### 6.2 Account replication over Mesh (workstream AR)

Port the design of `noli:crates/noli-gateway/src/secrets_sync/{mod,seal,lease}.rs` (738, 454 and 99 lines) on the fleet journal.

- **Operations:** `Key` (a machine's sealing key), `Envelope` (a sealed credential), `Lease`, `Withdraw{retain_local}`, `Reenable`, `NeedsSignIn`, `Grant`. Only ciphertext types can be serialised; Noli enforces that with a compile-fail test.
- **Sealing** (`seal.rs:256,279`): a random 32-byte content key encrypts the credential with ChaCha20-Poly1305, with `(group, account, version, author)` as associated data. For each recipient, an ephemeral X25519 agreement and HKDF-SHA256 derive a key that wraps the content key.
- **Recipients:** machines that published a key, hold the secrets grant and are not revoked. A machine can veto a recipient.
- **One refresher.** A lease per account (`lease.rs`). It does not expire on the clock: its holder keeps it until another machine takes it over. Only the holder rotates the token. Others ask the holder to refresh and receive the result through normal sync. A sign-in made on any machine takes the lease at the next epoch and seals the new record, so the newest sign-in is the one renewed and every machine receives it; a renewal never moves the lease (issue #231, 2026-12-14). Takeover needs the holder unreachable, on the claimant's monotonic clock, for more than 15 minutes (`lease.rs:7`), and the credential within 2 minutes of expiry. A reachable holder that lets the claimant's access-only copy stay expired, with no renewal, for as long counts as unreachable: it is not doing its job either. A claimant renews only once its claim has stood for a minute, so claims made at once by connected machines settle before anyone spends the refresh token (issue #211, owner, 2026-12-14). Competing claims go to the higher epoch, then the smaller holder id. Noli states this is not partition-proof (`noli:docs/gateway/inventory.md:36`); two refreshers in a split fleet cost one sign-in.
- **Sessions follow the credential.** When an account's `credentialGeneration` changes, an idle session relaunches with the new token before its next turn. A Claude renewal revokes the old access token at once (spike S1), so a session in the middle of a turn fails with an auth error, here and on every machine holding a replicated copy. An auth failure on a credential that changed since the session launched is therefore not a cooldown: the session relaunches with the new token and resumes the turn once. A machine that has not yet received the new token waits for it within the turn's deadline. S2 decides the same for Codex.
- **Scope.** "This machine only" accounts are never published. `Withdraw{retain_local: false}` is a permanent tombstone; `true` keeps the account on its author only.
- **Admission.** The host approves fleet sync per controller (section 5.2), and each domain has its own grant. A new sync pairing between the owner's machines grants every domain on each side, by that side; pairings from before keep their choices (section 16, 2026-12-15). A machine reached only through paired machines is admitted per domain when a chain of `fleet.members` statements reaches it and every hop grants that domain; a machine this one pinned is never admitted that way (section 16, 2026-12-14).

**UI.** Settings → Mesh, per paired machine: "Share accounts and settings", with a switch per domain. Settings → Providers, per account: "This machine only", and which machine holds the refresh lease.

### 6.3 Fallback routing (workstream FB)

**What T3 has.** `fallbackModelSelection` (`settings.ts:1506`) is used only when a new thread's default model has no quota (`packages/shared/src/usageLimits.ts:81`). `UsageLimitRecoveryWorker` re-sends "Continue where you left off." after the reset, on the same selection. Background text generation already falls back across instances and models (`apps/server/src/textGeneration/TextGeneration.ts:118-152`). Nothing reacts to a failed turn by choosing another account or model.

**Policy.** A subset of `noli:crates/noli-gateway/src/policy/model.rs` (370 lines), stored in the `policy` domain with per-machine overrides:

```
RoutingPolicy {
  schedule
  apiKeyFallback                          (default on)
  keepConversationsTogether
  switchWhen { limitReached, modelUnavailable, overloaded, authFailed }
  switchBack: next_turn | when_available | never
  patience { maxWaitSeconds }
  chains: role -> { primary, effort, fallbacks[] }
  autoEffort, prewalk                     (sections 6.4 and 6.6)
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
3. Record the reason on the new run and show one quiet, read-only timeline row (below).

`ProviderSwitchService.plan` (`ProviderSwitchService.ts:64`) and `decideProviderSessionTransition` (`ProviderSessionTransitionPolicy.ts:32`) already choose between those transitions.

**Keep work moving.** This is the owner's first priority for routing. A provider that runs out must not stop a thread.

- The turn that hit the limit ends as moved, not as failed. There is no error banner, no red state and nothing to click.
- One compact row says what happened and what happens next, for example "Claude (work) reached its limit. Continuing on Codex." It shows the reset time and takes no input.
- The continuation starts by itself as a new turn on the next provider and picks the request up where it stopped. A turn that did no work re-sends its prompt. A turn that did work (a command, file change, tool call, search or subagent; assistant text alone does not count, since a limit notice arrives as text) sends "Continue where you left off." instead. Claude and Codex accounts share one home, so the session resumes with the partial turn; elsewhere the handoff keeps that run.
- The thread stays "working" in the sidebar across the switch. The composer shows the new provider and account.
- No error notification is sent for a turn that was moved.
- The `onUsageLimit` setting (Settings → Threads → Usage limits; owner, 2026-12-14) chooses what a usage limit does: move (default), ask first, or wait. Ask records an offer that upstream's limit banner shows as one more action; it asks once per user turn, and the turn's later moves follow that answer. Delegated and scheduled threads never ask. Stop ends a wait or an offer. A rate limit follows `switchWhen.limitReached` regardless.
- When nothing serves now and another account of the harness frees up before the failed one, the thread waits for it and moves then. Otherwise upstream's recovery (resume at reset, snooze) takes the turn exactly as before. Noli adds to it and never switches it off, so a turn Noli does not move always has an owner.
- A thread pinned to an account that is out starts its next turn or queued run on another account of the harness, and returns to the pin when the pin can serve. Under Ask this needs a move the user already accepted on that thread. A wake that replays what its own session holds stays on that session's account.
- Wakes, resumes and delegated results move like a message the user wrote. A move never waits for the session it leaves (owner, 2026-12-23): it ends that session, starts once the session is confirmed gone, and fails the turn when that cannot be confirmed. Only an automatic move waits, for at most two minutes, and only for a command the agent said it waits for. When Claude runs out while work goes on and another subscription serves the same model, Noli hands the running process that account's sign-in instead, so the work goes on; where the process does not take it, the move ends the session as usual. The next turn is told what was cut off and what had finished unseen. When nothing forces a move, the account that runs the thread's background work keeps the thread until that work ends. While a Claude session is held by its limit, a wake that only hits the limit again becomes no turn (`apps/server/src/orchestration-v2/Adapters/claudeLimitHold.ts`).
- Queued messages keep their order. After a failed turn the fallback worker decides when the queue goes on: behind the turn if it moves, after the answer if it is offered, and at once if nothing will move it. While the latest turn is on its limit, the first queued message says it waits for it.

T3 today ends such a turn as failed, with class `usage_limit`, and shows it as an error. That presentation is the part that changes: a moved turn does not set the thread's last error (`apps/server/src/orchestration-v2/ProjectionStore.ts:2510,6055`).

**Limits.**

- At most eight fallbacks per user turn, and at most three in a row after runs that did no work. These caps are the fork's own; Noli's limit of three is retry rounds per model. Each account that reaches its limit cools until its reset, so a working turn can move through a pool without looping.
- Skip a fallback that cannot serve: all its accounts refuse, or it cannot be routed. The failure that triggered the fallback stays the reported one (`noli:crates/noli-gateway/src/exec/engine.rs:326-335`).
- No fallback on `validation_error`, with one exception to carry over. Anthropic answers an API key that has no credit with HTTP 400 `invalid_request_error`. Noli treats that as quota exhausted and moves to another account (`noli:crates/noli-gateway/src/exec/error.rs:103-118`). Classify it as `usage_limit` in the Claude adapter.
- No fallback on `permission_error` that is not an auth failure.
- A cross-driver handoff ends the thread's live background work, as every move does.
- If nothing is eligible, T3's wait-for-reset behaviour applies, as described above, unless another account frees up first.
- Switch back: at the next user turn the resolver returns to the primary once its cooldown has passed, unless `switchBack` is `never`.

In Noli, `SwitchBack` and `RouterConfig::fallbacks` have no effect inside the gateway; OMP implements them. The fork implements them itself.

### 6.4 Auto effort (workstream AE)

**In Noli** the default effort is `"auto"` (`noli:policy/model.rs:368`). Noli passes it to OMP, whose classifier picks a level for each prompt with the `judge` role, capped by `providers.autoThinkingMaxEffort`. The fork has no OMP, so it needs its own classifier.

**Design.**

- Add `auto` as a value of the effort option in `ProviderOptionSelection` (`packages/contracts/src/model.ts:56`) for models that expose effort levels.
- New `apps/server/src/routing/AutoEffort.ts`. For each new user turn it asks the `judge` role for `{effort, confidence}` through `TextGeneration.generate` (`TextGeneration.ts:80`), whose runner accepts an `outputSchema`.
- Choices are the model's own levels, capped by a "highest automatic effort" setting.
- Run it in the resolver of section 6.1, in parallel with the rest of turn setup. Record the resolved level on the run; the adapters already translate a level (`CodexAdapterV2.ts:984`, `ClaudeAdapterV2.ts:2723`).
- Classify only new user-written tasks. Skip steering and automatic continuations (OMP's rules).
- Fail open: a late, failed or unsure answer keeps the thread's last automatic level, or the model's default on a first turn. A late or failed answer to a new task uses the higher of the two, so an outage cannot hold a thread on a low level. The judge reads only the new message, so "yes, go ahead" after a hard plan is unsure, and the hard plan's level is the right one.
- **A Labs setting, off by default (owner, 2026-12-22).** `autoEffortEnabled` turns on everything the effort judge does: Auto effort as a level in the effort list, "Use as default effort" for new threads, the highest automatic level, the judge model and its fallback, and automatic prewalk (section 6.6). Off asks no judge. One switch covers every harness.
- **Judge fallback (owner, 2026-12-22).** A second judge model is asked at once when the first cannot answer, and beside it after 2 s. A turn never waits more than 4 s in all.
- A usage fallback to another model keeps Auto effort on the thread when that model offers it.

**Once per thread where a new level loses the prompt cache (owner, 2026-12-23).** An effort change keeps the cache only where the harness sends the new level after the cached prompt: Claude Code on Opus, Sonnet and Haiku 5.5 and Fable 5.1 or later, and Codex on GPT-6 or later. Those models are rated for each new task. Every other model holds the level its thread first sent, a default that stood in included: older Claude and Codex models, OpenCode (not measured) and Antigravity, where Google documents that a new thinking level invalidates the whole prefix. A fresh context, or a level picked by hand in between, starts a new pick.

**The composer shows effort as an icon (owner, 2026-12-23).** A wand for Auto effort and the model picker's braille meter for every level, at one width. The owner rejected the brain it first used: web and desktop draw effort only as the meter, in the composer, status bar and timeline. Appearance can still show the level's name. The choice has its own setting key: older devices all hold the old default, and an older fleet member refuses an exchange that carries a value it does not know.

### 6.5 Auto model selection (workstream AM): removed

**Removed 2026-12-22 (owner).** Noli shipped a port of Noli's auto model: a judge chose a model and an effort once per thread from the Pareto frontier of benchmark intelligence against task cost. The frontier was almost all small OpenAI models and the judge preferred the cheaper pair, so threads started on models the owner would not have chosen. The user picks the model; Auto effort (section 6.4) picks the level. An older client or thread that still names Auto runs on the default model.

- **The snapshot, as Noli does it (owner, 2026-12-12).** The fork commits Noli's bundled `models.json` and `provenance.json` byte for byte. It refreshes from `MelonSmasher/model-data` every 8 hours, checking the Ed25519 signature against the pinned key, and keeps the last good copy under the state directory (`noli:crates/noli-gateway/src/benchmarks/mod.rs`). A release build bundles the newest signed snapshot (`noli:app/scripts/benchmarks/prepare.ts`). That is one call-out, to `raw.githubusercontent.com`, on the outbound allowlist. Usage reads model prices from it, so it stays.

### 6.6 Prewalk (workstream PW)

**In Noli** prewalk is an OMP feature that Noli configures (`noli:crates/noli-adapter-omp/src/prewalk.ts`, 464 lines, all OMP session calls). The planning model inspects the repository and makes a todo list. At the first edit, OMP switches the same session to a cheaper model, which continues from a checklist. It is one-shot. Auto-prewalk asks a judge whether a task suits it and arms only at probability 0.70 or more.

**Why it cannot move as is.** OMP owns the agent loop and can change model between two assistant messages. In T3 the vendor agent owns the loop, and a turn is its whole run.

**Design.**

- **First version: hand off at the turn boundary.** T3 has an interaction mode `plan` (`packages/contracts/src/providerPolicy.ts:45`) and `sourcePlanRef` on dispatch (validated at `Orchestrator.ts:8357-8381`). The client can send it (`packages/client-runtime/src/operations/commands.ts:902`), but no web caller does.
  1. An armed turn runs in plan mode on the planning model.
  2. When it ends with a proposed plan, the server dispatches the implementation turn on the target model with `sourcePlanRef` and an implementation checklist (`packages/provider-core/src/server/runtimeInstructions.ts`).
  3. Within one driver this is a model switch inside the session. Across drivers it is a transcript handoff, which costs a replay; default the target to the same driver.
- **Settings:** `prewalk{enabled, from, into, auto: off | suggest | on}`. Noli's default target is `@smol`.
- **Auto-prewalk:** set in Labs under Auto effort, and off with it: the same judge call as auto effort, with OMP's three routes (`prewalk`, `primary`, `direct`), the 0.70 threshold, and fail open.
- **Manual selections win.** Choosing a model or effort during the handoff cancels it.
- **Later, for Claude only:** switch model inside a running turn at the first edit, if the Agent SDK allows a model change on a live query `[INFERENCE]`. Spike S5.

**Difference to state in the UI:** in Noli the planner begins the change before handing off. In the fork it hands off when the plan is complete.

### 6.7 Judge calls (workstream JD)

**The problem.** Auto effort, automatic prewalk, thread titles, commit messages and transcript clean-up each need one small model call. Through a vendor client, T3 starts a new client process for every call, with a 180 s timeout (`apps/server/src/textGeneration/ClaudeTextGeneration.ts:45,335-380`, `CodexTextGeneration.ts:41,341-377`). A judge that slow either delays every turn or always misses its deadline.

**Design.**

1. **Measure first** (spike S14): the time for one short classification on each harness, cold and with a session kept warm.
2. **One judge service**, `apps/server/src/routing/Judge.ts`, in front of `TextGeneration`. Every caller gives a deadline. A late or failed answer returns "no opinion", and the caller proceeds with its default.
3. **A warm session per harness.** Keep one idle client session alive for judging and close it after a quiet period. A session that grows history is replaced after a fixed number of calls.
4. **A second source: a managed API key.** T3 can generate text through a plain model API (`openaiCompatible`, `anthropic`: `apps/server/src/textGeneration/textGeneratorDrivers.ts:266-269`). Give the judge an API-key account from the vault, replicated like any other account. The routing policy's `judge` role says which source leads.
5. **Deadlines come from the measurement.** The fixed 4 s in section 6.4 is replaced by what was measured: 2.5 s for a Claude source (`evals/auto-effort`, 2026-12-22; S14's 1 s dropped nearly half of its answers in use), and S14's 2.5 s for Codex and 4 s for Antigravity, keyed by the source that answers. The judge starts with the turn and runs while its session opens. The turn waits for the answer only until the source's deadline; past it, the turn proceeds at the level section 6.4 names. A session that is already open would otherwise drop nearly every answer, and Auto effort is opt-in, so this bounded wait is its accepted cost.
6. **Cost is visible.** Judge calls spend subscription allowance. Record them under their own purpose in usage.

If a harness cannot answer fast enough by either route, its automatic features stay off and Settings says why.

### 6.8 Credentials inside agent processes (workstream CS)

**What changed.** In Noli the agent never saw a provider credential: a separate worker held it. In the fork the vendor client is the agent, so its shell and its tools can read what the client's home and environment hold.

**What can be reached**, measured by spike S15 on 2026-12-12 from a shell the agent ran inside a tool call (Claude Code, Codex and Antigravity at their pinned versions, Linux):

| Client       | What the agent's tool can read                                                                                     | How long it lasts                                      |
| ------------ | ------------------------------------------------------------------------------------------------------------------ | ------------------------------------------------------ |
| Claude Code  | Nothing of the credential: the client keeps `CLAUDE_CODE_OAUTH_TOKEN` out of its tools' environment                | An access token of about 8 hours                       |
| Codex        | `auth.json` in the account's shadow home (`CODEX_HOME`): the access token, `refresh_token` empty                   | An access token of about 10 days                       |
| Antigravity  | The token file in the account's profile: the access token, no refresh token                                        | 60 minutes                                             |
| `gh`, `glab` | The profile's config file (spike S4)                                                                               | GitHub: does not expire. GitLab OAuth: about two hours |
| Every client | Every path the owner can read: tools run as the owner's user. The file vault the spikes use was listable from each | Until the file is removed                              |

The last row is the boundary. Environment scrubbing and a dead D-Bus socket keep credentials out of reach by accident, not against an agent that looks: a tool can name the real session bus or open any owner-readable file itself, and the server's vault (`<stateDir>/secrets`, owner-only files) is one. Keeping refresh tokens out of session profiles shortens what a careless agent leaks; it does not hide the vault from a deliberate one. Only a separate user or sandbox for the agent would. **Decided 2026-12-12 (owner):** accepted for now; a separate-user or sandbox option is deferred because it means splitting the ownership of every workspace, provider home and socket on both systems. `docs/agent-credentials.md` tells users the boundary is their account.

**OpenCode (spike OC-S1, 2026-12-13).** An OpenCode account's endpoint key reaches only its instance's `opencode serve`, as `NOLI_OC_KEY`, which the generated config names as `{env:NOLI_OC_KEY}` (decision D3). The client's shell tool inherits that variable, so the agent can read the key until it is revoked; a key file would be no safer, since the agent's tools can read any file the client can. This is the one client that takes its credential by environment against the rule below. `docs/agent-credentials.md` has the row.

**Rules.**

- A session never holds a refresh token (section 6.1).
- When a client accepts a credential by file or by environment, use the file. An environment variable is inherited by every process the agent starts.
- When a client can keep its own environment away from the tools it runs, switch that on.
- For a vendor whose sign-in mints a key, prefer one key per machine if the vendor allows it, so one machine can be cut off without signing the others out.
- Write the result down where a user can read it: what an agent on each harness can reach, and for how long.

The threat model is written from that table before accounts ship in M3.

### 6.9 Delegation, review and council (workstream DL)

**What is lost.** In Noli a thread's subagents could run on another provider, through roles. A vendor harness keeps its own subagents inside that vendor. With every other driver removed, nothing in the fork can run Grok, a metered API key outside the three vendors, an OpenAI-compatible endpoint, OpenRouter or a local model. Say so in the release notes.

**What T3 gives in exchange.** Agents get tools that start work on any provider (`apps/server/src/mcp/toolkits/orchestrator/tools.ts:78-96,229`):

- `delegate_task` starts a child agent from a task text alone, on a chosen provider and model, optionally in its own worktree.
- `orchestrator_capabilities` lists the providers, models and options it accepts.
- `create_threads` opens new top-level threads.

**Design.**

- The resolver of section 6.1 runs for delegated children too. A child gets account routing and the fallback of section 6.3.
- The routing policy gains the roles `review` and `council-1` to `council-3`, each a provider and a model. As in Noli, council roles must be configured one by one, and an unconfigured one is not replaced by the default (`noli:crates/noli-server/src/model_roles.rs`).
- A read-only agent tool returns the resolved roles, as Noli's `noli_model_roles` does, so an agent can hand a role to `delegate_task`.
- Noli's review and council skills are rewritten for these tools. That is the part of section 12, items 3 and 4, this workstream covers.

## 7. Forge (workstream FG)

**Direction.** Stop where Noli's forge and Tasks are today. Treat `gh` and `glab` the way section 6 treats Claude Code and Codex: a managed binary, a private profile per account, credentials in the vault, replicated over Mesh, one refresher.

**Noli today, not ported:** `noli:crates/noli-forge` (36.7k lines), server `forge_*.rs` (18.1k), core `forge*` and `task*` (10.6k), server `task_*` (8.7k). It uses native HTTP with its own GitHub App and GitLab OAuth sign-ins and a durable approval journal. Its own forge code never runs `gh` or `glab`, and it ships neither.

One thing Noli does do for the CLIs: it points managed agent sessions at the user's own `gh` and `glab` logins by setting `GH_CONFIG_DIR` and `GLAB_CONFIG_DIR`, because its private `XDG_CONFIG_HOME` would otherwise hide them (`noli:crates/noli-adapter-omp/src/profile.rs:94-143,451-473,569-573`; `noli:docs/forge-reviews.md:97`). It passes none of its stored forge credentials to them and strips `GITLAB_TOKEN`. Item 7 below goes further.

**T3 today.**

- GitHub: the token comes from a saved Settings token, the "T3 Code for GitHub" device sign-in, `GH_TOKEN`, or `gh auth token`, in the order at `packages/source-control-github/src/server/GitHubCredentials.ts:236-268`. Every later call is REST or GraphQL.
- GitLab: everything runs through `glab` (`packages/source-control-gitlab/src/server/GitLabCli.ts:551-575`). T3 never holds a GitLab token.
- Both binaries are bare names on `PATH`. Children inherit the server's environment, which on desktop is the user's login shell.
- GitHub can choose an account per host. GitLab has one login per host.
- `gh` reads its token from the keyring and leaks `dbus-launch` processes on headless hosts (`packages/source-control-github/src/server/gitHubCliProcess.ts:6-12`).

**Design.**

1. **Managed binaries.** `gh` and `glab` come from section 5.4. Replace the `command` literals and discovery `executable`s with the active managed path. All spawns go through `SourceControlHost.process.run` (`packages/source-control-core/src/server/SourceControlHost.ts:16,83`), which already takes `env`:

   | Injection point                                                           | Covers                                                             |
   | ------------------------------------------------------------------------- | ------------------------------------------------------------------ |
   | `makeGhProcess.run`, `gitHubCliProcess.ts:44`                             | Every `gh` spawn but one                                           |
   | `GitHubHttpClient.ts:18-31`                                               | `gh config get http_unix_socket`; route it through `makeGhProcess` |
   | `GitLabCli.run`, `GitLabCli.ts:561`                                       | Every `glab` spawn outside discovery                               |
   | Discovery, `packages/source-control-core/src/server/discovery.ts:214,290` | Version and auth probes                                            |

2. **Private profile per account.** `<base>/forge-clients/<accountId>/{gh,glab}` is set as `GH_CONFIG_DIR` or `GLAB_CONFIG_DIR`. The environment is built, not inherited: no `GH_TOKEN`, `GITHUB_TOKEN`, `GH_HOST`, `GITLAB_TOKEN` or `OAUTH_TOKEN` from the user's shell. `DBUS_SESSION_BUS_ADDRESS` is set to a socket that does not exist, not unset: with it unset, the D-Bus client `gh` and `glab` use for the keyring falls back to `/run/user/<uid>/bus`, the user's real session bus (found while writing spike S4). The same holds for every managed client's environment. Nothing in the fork sets those config-directory variables today; they arrive only by inheritance from the desktop app.
3. **Credentials in the vault.** A forge account is an account record of kind `github` or `gitlab` with `identity{host, login}`. The server writes the profile's config file from the vault when the credential changes, with mode 0600, in the tool's file-storage form so no keyring or D-Bus is involved. Machines that do not hold the refresh lease get the access token only.
4. **Sign-in through the official client.**
   - GitHub: `gh auth login --web` in the private profile is a device flow. It prints a code and a URL, so it works for a remote machine. Read the token back, store it, and clear the file.
   - GitLab: a personal access token pasted in Settings, or `glab auth login`. glab's browser sign-in returns to a loopback port, so it works only on the machine with the browser `[INFERENCE]`. Sign in on the machine you are at; replication carries the account to the rest.
5. **Refresh.** GitHub tokens issued to `gh` do not expire `[INFERENCE]`. GitLab OAuth tokens expire after about two hours and rotate their refresh token `[INFERENCE]`, so GitLab OAuth accounts use the lease of section 6.2. The refresher runs one `glab` call in a separate profile that holds the refresh token, then reads the rotated pair back into the vault. Spike S4.
6. **T3's HTTP GitHub client** takes the token from the vault. Add a `managed` source ahead of `settings | app | env | gh` in `GitHubCredentials.ts:37` and `GitHubRequestPolicy.ts:308-337`.
7. **Agent shells.** When the server starts a provider session for a thread, put the managed binaries first on `PATH` and set `GH_CONFIG_DIR` and `GLAB_CONFIG_DIR` to the profiles bound to that thread's project. An agent's own `gh pr create` then works on a machine where nobody ever ran `gh auth login`. The agent can read the token from that profile, as it can today with `gh auth token`. Noli sets the same two variables today, but to the user's own login directories.
8. **Git over HTTPS.** Clone and push use the user's git credential helper today. Add `credential.helper` pointing at the managed `gh auth git-credential` or `glab auth git-credential` through `serverGitConfigEnv` (`apps/server/src/vcs/VcsProcess.ts:255-277`). SSH remotes are unaffected.
9. **Binding.** `sourceControlHosts[kind].hosts{host:{account}}` selects per host. Add a per-project override, and show the repository and acting account wherever a write happens.
10. **Remove.** The "T3 Code for GitHub" sign-in (`GitHubAppSignIn.ts`, `SourceControlAppSignInSettings.tsx:84`) depends on T3's GitHub App registration and name. Turn the `env` and `PATH` sources off by default, behind one setting: "Use this machine's own `gh` and `glab` login". That setting is what Noli and T3 both do today.

**Kept from T3 unchanged:** pull request and issue tools (`apps/server/src/mcp/toolkits/pullRequests/`), workflows (`apps/server/src/workflows/`), `pullRequestWatch.ts`, `ThreadSettlementService.ts`, and the provider-specific transports.

**Provider setup (#268).** Use the server registry for both first run and Settings. Managed GitHub and GitLab profiles can share credentials over Mesh. A paused host or an unavailable explicit assignment must suppress machine fallback. Server operations resolve access on each call. Running agents and terminals keep their launch environment until restarted, so Settings must tell the owner to restart them after a pause or reassignment. Older shared defaults have no record of whether a person chose them or sign-in created them. Keep them blocked when unavailable until the owner clears or replaces the assignment, since silently switching to a different identity could send writes from the wrong account. Other profiles stay on the target machine. Use separate secret slots for GitCafe, Bitbucket and TanStack Source and separate CLI homes for Origin, Azure DevOps, Forgejo/Gitea and CLI sign-ins for GitCafe and TanStack Source. Resolve the checkout’s project override before the provider default. Use the machine login automatically only when neither is assigned. Forgejo/Gitea defaults apply per HTTPS host and port. If an SSH remote could be an alias for a configured server and has no matching default, require the project to choose a profile or explicitly choose machine credentials. Offer managed Origin, GitCafe (with a private Bun runtime) and Gitea on supported machines. Keep installed clients usable when no managed copy is present. Forgejo and beta TanStack Source stay external until their publishers supply checksums. Azure DevOps uses the system Azure CLI with its extension. Probe `fj` and `gt` separately and check the Azure DevOps extension. Bitbucket uses its API. Keep existing saved tokens and environment precedence. A display label alone grants no access. For the machine-local providers, profile selection applies to Noli’s own integration calls. Origin also supplies the Git HTTPS helper. Standalone CLI commands in agent sessions and terminals retain their machine configuration so that choosing one provider never redirects the whole shell’s home directory.

**Lost against Noli, on purpose:**

- Approval of each write against its exact payload, the approval journal and its reconciliation. T3 gates write tools only by client capability (`apps/server/src/mcp/McpToolAccess.ts:223`); its one prompt is for push hooks.
- Releases and tags, attestations, variables, boards, work items and CI-log consent.
- Tasks: admission, manual Start, schedules, watchers, dispatcher, coordinator, snapshots. T3's workflows are the replacement.

**No approval prompts.** Decided by the owner: forge writes are frictionless, as in T3. No gate is added to the write tools.

## 8. Auto-update (workstream U)

**Noli has an app self-updater.** Linux AppImages have updated themselves since 0.1.1. macOS and Windows support is merged on `staging` (commit `5daef3b7`, 2026-12-10) and is not released yet: it is in neither `v0.1.2` nor `main`. The first version of this plan read a `main` from before both and said the opposite. Port Noli's updater; do not restore T3's.

### 8.1 What Noli's updater does

Sources: `noli:docs/desktop-updates.md`; `noli:app/src-tauri/src/desktop_update/` (`mod.rs` 545 lines, `channel.rs` 316, `discovery.rs` 212, `install.rs` 359, `journal.rs` 461); `noli:crates/noli-update-manifest/src/` (`lib.rs` 495, `cli.rs` 245). File names in the table are in those two directories.

| Step            | Behaviour                                                                                                                                                                                                                                                                                                                              | Source                                                                                  |
| --------------- | -------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- | --------------------------------------------------------------------------------------- |
| Check           | 3 s after start, then every 6 hours, or on request. After a failure: 15 minutes, doubling, capped at 6 hours. It honours `Retry-After` and `X-RateLimit-Reset`                                                                                                                                                                         | `mod.rs:259-305`; `discovery.rs:9-10`, `retry_delay`                                    |
| Feed            | Anonymous `GET api.github.com/repos/MelonSmasher/noli/releases/latest`, then `noli-updater.json` from that exact tag. No proxy, no referer. At most three redirects, only to GitHub's own hosts                                                                                                                                        | `discovery.rs:69-72,114-137`; `lib.rs:18-19,33-51`                                      |
| Bounds          | Release JSON 4 MiB, manifest 256 KiB, payload 1 GiB                                                                                                                                                                                                                                                                                    | `lib.rs:21-23`                                                                          |
| Offer           | Stable releases only. Drafts, prereleases and versions that are not newer are refused. A release with no manifest, or with no payload for this target, is offered as a link                                                                                                                                                            | `lib.rs` `evaluate_release`, `select_payload`; `discovery.rs` `discover`                |
| Install channel | `self` (with `requires_admin` on macOS), `link{reason}` or `managed{reason}`. `self` needs one of: an outer AppImage that is writable in a writable directory; a macOS bundle that is not translocated and not on a read-only volume; a per-user NSIS install under the user's profile. Flatpak is `managed`. Source builds are `link` | `channel.rs:39-46`, `classify`, `locate`                                                |
| Download        | Only after the user chooses **Update and relaunch**                                                                                                                                                                                                                                                                                    | `mod.rs:117-146`; `install.rs:44-63`                                                    |
| Verify          | Asset name and tag, size, SHA-256, a minisign signature from a pinned key whose signed comment carries the file name and version, and the package's magic bytes and architecture                                                                                                                                                       | `lib.rs` `verify_payload`, `check_signed_binding`, `check_package`                      |
| Hand-off        | Save drafts. Fence and drain the bundled server. Check that the running executable is still the file that started (device, inode, size, modification time). Take a lock for this install. Write `attempt.json` and a backup of the previous build                                                                                      | `install.rs:133-166,231-274`; `journal.rs:28-40`, `start`; `channel.rs` `file_identity` |
| Install         | AppImage: replace the file. macOS: swap the whole `Noli.app`, asking for an administrator if the user cannot write it. Windows: stop services, start the new NSIS installer in update mode without elevation, exit                                                                                                                     | `install.rs:67-96,215-229`                                                              |
| Confirm         | The new build reads the journal, then waits for its window and for its bundled server to report the new version, up to 180 s. Attempt phases: `handoff`, `confirming`, `interrupted`, `relaunch_failed`, `health_failed`                                                                                                               | `mod.rs:22`, `reconcile`, `confirm_running`; `journal.rs:19`                            |
| Recover         | A failed attempt shows a recovery notice with the backup path. The user acknowledges it. Nothing retries by itself                                                                                                                                                                                                                     | `mod.rs:516-545`; `docs/desktop-updates.md`, "Recovery"                                 |

Noli uses `tauri-plugin-updater` only for the last verify-and-install call (`install.rs:84-96`). Discovery, the offer, the journal and the health check are Noli's own code.

It does not cover Flatpak, source builds, headless or remote servers, or phones.

**Release side** (`noli:.github/workflows/release.yml:49-240`, `desktop-artifacts.yml`):

1. On a stable tag, build and smoke-test five payloads: `Noli_<v>_amd64.AppImage`, `Noli_<v>_aarch64.AppImage`, `Noli_<v>_aarch64.app.tar.gz`, `Noli_<v>_x86_64.app.tar.gz` and `Noli_<v>_x64-setup.exe`. The fork builds two of them: the amd64 AppImage and the aarch64 macOS bundle (section 9).
2. Qualify each one: an older packaged build updates itself to the exact final payload against a loopback feed (`noli:app/scripts/qualify-desktop-update.ts`, `qualify-native-desktop-update.ts`).
3. A `release-signing` environment with required reviewers signs the payloads. The private key never reaches pull-request CI.
4. `noli-update-manifest build` checks the signatures and writes `noli-updater.json`.
5. Create a draft release, download its assets again, check `SHA256SUMS`, run `noli-update-manifest verify`, and match each payload's digest to its passing qualification report.
6. Publish. Mark it latest only if it is newer than the current latest. Prereleases are not signed for the updater.

### 8.2 Port to Electron

Keep the contract and replace the Tauri parts.

| Piece                      | In the fork                                                                                                                                 | Notes                                                                                                                                                                                                                                                                                                                                      |
| -------------------------- | ------------------------------------------------------------------------------------------------------------------------------------------- | ------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------ |
| Manifest and verification  | `packages/shared/src/updateManifest.ts`, used by the desktop app and by the release scripts                                                 | A port of `noli-update-manifest`. Minisign needs Ed25519 and BLAKE2b-512; both are in `node:crypto` `[INFERENCE]`. Take Noli's tests (`noli:crates/noli-update-manifest/src/tests.rs`, 275 lines)                                                                                                                                          |
| Discovery, state, schedule | New files in `apps/desktop/src/updates/`, in the Electron main process                                                                      | The same view model as `DesktopUpdateView` (`mod.rs:24-36`), so Noli's UI states carry over                                                                                                                                                                                                                                                |
| Install channel            | The same three channels                                                                                                                     | The AppImage runtime sets `APPIMAGE`; the macOS bundle comes from the executable path                                                                                                                                                                                                                                                      |
| Journal and health check   | The same files and phases                                                                                                                   | The health signal is the bundled server's version, which the desktop learns when it starts the server `[INFERENCE]`                                                                                                                                                                                                                        |
| Renderer bridge            | Update methods in `packages/contracts/src/ipc.ts` and `apps/desktop/src/ipc/methods/`                                                       | Base T3 had this shape (`base:apps/desktop/src/ipc/methods/updates.ts`). Main window only, as in Noli (`mod.rs:476-481`)                                                                                                                                                                                                                   |
| UI                         | A **Software updates** notice and a Settings section                                                                                        | Noli: `noli:app/src/lib/components/SoftwareUpdateNotice.svelte` (317 lines), `noli:app/src/lib/software-updates.svelte.ts` (349). Base T3 had React update components (`base:apps/web/src/components/sidebar/SidebarUpdatePill.tsx`, `UpdateEverythingDialog.tsx`); restore them as a starting point and drive them with Noli's view model |
| Managed policy             | `ManagedUpdatesPolicy` (`packages/contracts/src/managedPolicy.ts:47-56`, in the fork and inert) becomes the `managed` channel with a reason | Drop the policy's feed URL: the feed and the key are pinned                                                                                                                                                                                                                                                                                |

**The install step is the real work**, because `tauri-plugin-updater` did it for Noli:

| System         | What to write                                                                                                                                                       | Risk                                                                                                                                                                                                                               |
| -------------- | ------------------------------------------------------------------------------------------------------------------------------------------------------------------- | ---------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| Linux AppImage | Write the verified file beside the target, sync it, rename it over the target, sync the directory, relaunch with the AppImage variables removed                     | Low. Base T3 found that Electron leaks the AppImage runtime's descriptors into the relaunched process and worked around it (`base:apps/desktop/src/electron/ElectronUpdater.ts`, `CLOSE_INHERITED_FDS_THEN_EXEC`). Carry that over |
| macOS          | Unpack the `.app.tar.gz` beside the bundle, check its code signature and team, swap the bundles, relaunch. Ask for an administrator when the bundle is not writable | High. Node has no atomic swap call. It needs a small native addon, or two renames guarded by the journal `[INFERENCE]`                                                                                                             |

Linux first, then macOS. Windows ships too (section 9); its installer step is part of workstream P.

**Why not `electron-updater`.** Base T3 used it with an unsigned `latest*.yml` feed, and on Linux nothing but that feed's checksum `[INFERENCE]`. It has no journal and no health check, and base T3 already had to reach into its private methods. If the macOS install proves too costly, the fallback is `electron-updater` for that one system, with Noli's manifest check run on the downloaded file first.

**Existing installs.** Releases publish to `MelonSmasher/noli`, with Noli's manifest name and payload names unchanged. Any Noli build that can update itself will therefore offer the first T3-based release as an in-place update: Linux AppImages from 0.1.1, and macOS and Windows builds from the first release that carries their updater. Do not take that offer. It would swap the app and leave the old data where it is. The owner is the only one with existing installs and will do clean installs, so the plan builds no guard and no importer. Say so in that release's notes.

### 8.3 Managed tools

Section 5.4. Noli shows them in the same **Software updates** surface as the app, one row per tool and per machine (`noli:app/src/lib/software-updates.svelte.ts:9-19`).

### 8.4 Headless and remote machines (workstream HL)

**In Noli** the headless server is a normal install (`noli:README.md:46-58`): an archive per system with `serve`, `start`, `status` and `stop`; a script that installs a systemd user service without sudo; a `.deb`; and pairing from the terminal, with `mesh approve <request> --fleet-sync`. Its updater does not cover these machines; they are reinstalled by hand.

**In the fork today** the server runs headless (`node apps/server/dist/bin.mjs serve`) and has the Mesh commands (`apps/server/src/cli/mesh.ts`). There is no package, no service and no update. Base T3's service and launcher went out with T3 Connect.

**Why it cannot wait.** A client and a server must carry the same protocol number exactly (`packages/contracts/src/environment.ts:15`, `packages/contracts/src/environmentHttp.ts:114`). When a release changes it, every machine that cannot update itself becomes unreachable.

**Design.**

1. **Package.** One archive per shipped system holding the server, its runtime and the Mesh helper. It is listed in `SHA256SUMS` and in the updater manifest, as a new kind of target beside the desktop ones (section 8.1).
2. **Service.** A systemd user unit on Linux, installed without sudo as Noli's script does. A launchd agent on macOS.
3. **Enrolment from the terminal.** `mesh login`, `mesh status`, `mesh approve <request> --fleet-sync` (section 5.2).
4. **Update.** `noli update` verifies the archive against the same signed manifest and key as the desktop app, keeps the previous install, restarts the service, and checks the server reports the new version. It keeps the journal and recovery rules of section 8.1.
5. **Update from another machine.** A paired controller with full control can ask a server to update. Settings shows one button per machine and "Update all".
6. **The update request must survive a protocol change.** Serve it on its own small Mesh route beside `/api/mesh/session`, outside the versioned protocol, so an older server can still be told to update.
7. **When the numbers differ**, the client says which machine is behind and offers the update, never a bare connection error.

### 8.5 Signing and call-outs

- **Updater key.** A minisign key pair, separate from system code signing. The private key and its password live only in the `release-signing` environment, with an offline backup. Losing or rotating the key forces one manual upgrade. Planned: reuse Noli's existing key, since the releases stay in the same repository.
- **macOS.** Noli signs with a Developer ID and does not notarise. An in-app update carries no quarantine flag, so it relies on the updater signature and the bundle's signature. Notarisation matters for the first install.
- **Windows.** Shipped unsigned until there is a certificate, so SmartScreen warns; the release notes say so (section 9).
- **Call-outs.** `api.github.com` and `github.com` for the app, anonymously, on the schedule above, and the publishers of each managed tool. Add a setting that turns the checks off.

## 9. Systems (workstream P)

**Decided by the owner (2026-12-26).** A tagged release ships for every system T3 ships for, and for every one Noli 0.1.2 did. The owner does not test them all: support is best effort, users report what breaks, and fixes go into follow-up releases. **Never drop a system from a release because nobody here can test it.**

QA builds are separate and stay on two systems, because those are the machines the owner runs them on. An earlier version of this section applied that limit to releases; that was a misreading.

| System        | QA build           | Release                                                              |
| ------------- | ------------------ | -------------------------------------------------------------------- |
| macOS arm64   | app                | app, headless                                                        |
| macOS x64     | none               | app, headless                                                        |
| Linux x64     | AppImage, headless | AppImage, Flatpak, desktop `.deb`, headless archive, headless `.deb` |
| Linux arm64   | none               | AppImage, Flatpak, desktop `.deb`, headless archive, headless `.deb` |
| Windows x64   | none               | installer, headless                                                  |
| Windows arm64 | none               | installer, headless; the Mesh helper is the x64 one, emulated        |

A system no one here owns is built, started and updated on a hosted runner before it is published. That is the bar for release, not a sign-in to a real subscription.

**Shipping the Mesh helper.**

- The packaged server runs from inside the app's archive (`apps/desktop/src/app/DesktopEnvironment.ts:162-166`). A helper beside the server bundle would sit in that archive and could not be executed `[INFERENCE]`. Ship it as an extra resource, as the resource monitor is: `DESKTOP_EXTRA_RESOURCES` (`:1031`), `stageResourceMonitor` (`:2025`), `LINUX_REQUIRED_RESOURCE_EXECUTABLES` (`:1059`), the payload validators (`:3221`, `:3301`), and the runtime lookup in `apps/desktop/src/backend/DesktopBackendConfiguration.ts:166-191`.
- Pass the path to the server as `resourceMonitorPath` is passed (`apps/server/src/config.ts:99`). `apps/server/src/mesh/MeshHelper.ts:38-52` looks in `NOLI_MESH_BINARY`, beside the bundle, then `mesh/staged/`.
- `mesh/stage-helper.ts:330` already stages by target. A build stages the target it ships. Windows on ARM runs the x86-64 helper through Windows' emulation until the lock pins a Mesh Core release with `windows-arm64` (0.2.1).

**macOS on Apple silicon.**

| Item           | Detail                                                                                                                                                                        |
| -------------- | ----------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| Signing        | Sign the helper with the hardened runtime inside the bundle. Noli signs it as `codes.noli.mesh` in `noli:app/scripts/prepare-server.ts`, and does not notarise                |
| Socket path    | macOS allows shorter socket paths than Linux, and its temporary directory is long. Check the limit in `MeshPaths.ts:15`                                                       |
| Minimum system | The helper needs macOS 13.0 on Apple silicon (`mesh-core:README.md:204`)                                                                                                      |
| Prompts        | Expect the firewall prompt for incoming connections, and on recent macOS the local-network prompt `[INFERENCE]`                                                               |
| Keychain       | Electron's `safeStorage` works here. The prototype's keyring gap is Linux only: `DesktopConnectionCatalogStore.set` fails without one. Add a file fallback or a clear message |
| Updater        | The bundle swap of section 8.2 is the hardest single piece on this system                                                                                                     |

**CI.** Everyday checks and promotions run on two systems, macOS arm64 and Linux amd64; the release workflow builds and checks the rest. On each, run the prototype's checks against the packaged app: `.noli-prototype/checks/mesh-api.mjs` pair, route, revoke and helper-stop.

**What Windows needed**, now that releases include it: named pipes in `MeshPaths.ts`, `MeshControl.ts` and `MeshIngress.ts` under Mesh Core's Windows contract; folders only the user can open, for the secret store of section 5.3 and the helper's state; tool links that need no symlink rights; and a plain message when Noli runs elevated, which the helper refuses. The background service is upstream's scheduled task. Still open: updates install from the release page, not in the app, and the headless server has no `noli update`.

## 10. Mobile (outside this repository)

**Decided by the owner.** The phone app will be based on T3's mobile app, and it is not built in this repository.

**In this repository:**

- `apps/mobile` (1,994 files) and `apps/mobile-nitro` (1,035 files) are outside the workspace and import modules the fork deleted. Once the mobile repository has taken its copy, they go on the deletion list of section 14.
- The Mesh session route stays stable for the phone: `POST /api/mesh/session` (`apps/server/src/mesh/Mesh.ts:94-127`).
- `packages/client-runtime` and `packages/contracts` must be usable from the mobile repository at each release.
- The desktop shows the QR pairing hint (section 12, item 6).
- Phones get the pairing role without a shell (section 5.2).

**Notes kept for that work**, from reading both codebases:

- The phone is a Mesh controller only. Mesh Core ships that mode as an iOS xcframework (iOS 17 or later) and an Android AAR (API 26 or later), behind a C interface (`mesh-core:bindings/c/noli_mesh.h`).
- Take the Mesh half of `noli-mobile:modules/noli-runtime`, and leave its Rust client parts. noli-mobile's app code speaks Noli's old protocol and cannot talk to this server.
- `noli_mesh_dial` returns a socket and binds no port. The native module needs a loopback listener that dials once per connection: a port of `apps/server/src/mesh/MeshForward.ts:41-64`. T3's mobile app has the same kind of listener in its preview-tunnel module.
- With that listener, `packages/client-runtime` needs no change: register the paired machine as a bearer connection on a loopback URL, as the web client does (`apps/web/src/connection/platform.ts:269-292`).
- Remove T3's account and relay code from the app, and its relay push notifications. Nothing replaces remote push in the first version.
- Mesh Core's rules: one Go runtime and one node per process; a key protector and a state directory kept out of backups; Android reports its network before the first enable; suspend within 60 s of going to the background.

## 11. Radio and voice

### 11.1 Radio (workstream RA)

An internet radio player in the sidebar, off by default. Noli adapted it from the hermes-agent desktop radio (MIT, Nous Research). Its licence is kept beside the code as `apps/web/src/radio/LICENSE.hermes-agent` and listed in the licences panel (`third-party-licenses.config.json`, `customNotices`).

| Noli source                                                                                                                                             | Lines                    | Fork destination                                                     | Change                                                                                                                                                               |
| ------------------------------------------------------------------------------------------------------------------------------------------------------- | ------------------------ | -------------------------------------------------------------------- | -------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| `packages/presentation/src/radio/radio.ts`, `radio.test.ts`, `LICENSE`                                                                                  | 255, 253, 21             | `apps/web/src/radio/core.ts`, `core.test.ts`, `LICENSE.hermes-agent` | Same logic. The MusicBrainz User-Agent is `NoliRadio/<app version> (https://github.com/MelonSmasher/noli)`                                                           |
| `app/src/lib/radio/player.ts`, `player.test.ts`                                                                                                         | 391, 153                 | `apps/web/src/radio/player.ts`, `player.test.ts`                     | Renderer `<audio>` only: no desktop playback window, no native samples, no `audio-unavailable`. The analyser meter, the CORS retry and the 15 s timeouts are kept    |
| `app/src/lib/radio/radio.svelte.ts`, `radio.test.ts`                                                                                                    | 102, 132                 | `apps/web/src/radio/state.ts`, `state.test.ts`                       | A module singleton behind one `Atom.make` atom; it follows `localStorage["noli.radio.enabled"]` through `subscribeLocalStorageKey`, so playback outlives the sidebar |
| `app/src/lib/components/RadioTool.svelte`, `RadioTool.test.ts`                                                                                          | 182                      | `apps/web/src/radio/RadioTool.tsx`, `RadioTool.browser.test.tsx`     | React, the fork's Popover. One line in `SidebarChrome.tsx` places it after the Back/utility conditional, so it shows on Settings and Usage too                       |
| `app/src/lib/components/settings/RadioSettings.svelte`                                                                                                  | 14                       | `apps/web/src/radio/RadioSettingsRow.tsx`                            | A device preference (`useLocalStorage`), not a client setting. One line in `SettingsPanels.tsx` (Sidebar section) and one entry in `settingsSearch.ts`               |
| `app/src/lib/components/Composer.svelte` (`noli:dictation-recording`)                                                                                   |                          | `apps/web/src/radio/dictation.ts`                                    | One call in `apps/web/src/speech/useEnvironmentSpeechInput.ts` announces recording start and end; the player ducks and resumes on a paste, as in Noli                |
| `app/src/lib/radio/playback.ts`, `stream-samples.ts`, `app/static/radio-player.*`, `app/src-tauri/src/radio.rs`, `radio_playback.rs`, `radio_output.rs` | 87, 60, 70, 900, 250, 57 | Not ported                                                           | Desktop isolation and the native meter; see below                                                                                                                    |

- **Playback (decided).** Renderer `<audio>`, no hidden window. Noli's separate web view works around WebKitGTK stalls; Chromium runs audio in its own process. The desktop policy already allows it (`media-src ... http: https:` at `apps/desktop/src/electron/ElectronProtocol.ts:84`; `connect-src` allows `https:`), and the browser-served page sends no CSP that blocks it.
- **Level meter (decided).** No native meter. The WebAudio analyser draws levels for streams that allow CORS; others play without CORS and show `LIVE` instead of a trace (WebKit always does).
- **Status.** `paused`, `connecting`, `live`, `error`, `elsewhere`. `audio-unavailable` came only from Noli's PulseAudio probe and is dropped.
- **Insecure contexts.** A browser client over plain http has no `navigator.locks` and no `crypto.randomUUID`. Artist lookups then pace only within the window, and the playback channel uses a non-crypto window id.
- **Network.** Only while the radio is enabled and in use, all from the renderer (browser fetches and media requests), none from the server:
  - Preset streams on play: `stream.nightride.fm` (chillsynth, nightride, darksynth, spacesynth), `stream.radioparadise.com`, `stream.surfernetwork.com`, `kexp.streamguys1.com`, `fluxfm.streamabc.net`, `media01.gamingnow.net:8010`.
  - Any HTTPS stream host the user picks from search results.
  - Station search, after 2 typed characters and a 350 ms pause: `de1.api.radio-browser.info/json/servers`, then up to 3 `*.api.radio-browser.info` mirrors (`/json/stations/search`).
  - Now playing, every 25 s while the picker is open, the page is visible and a Nightride or EVE Radio stream is live: `stream.nightride.fm/status-json.xsl`, `media01.gamingnow.net:8010/status-json.xsl`.
  - Artist credit: `itunes.apple.com/search`, then `musicbrainz.org/ws/2/artist/` (at most 2 calls, paced 1.1 s apart, cached for 24 h).
  - Artist profiles (`music.apple.com`, `open.spotify.com`, `*.bandcamp.com`, official sites) and station homepages open in the system browser only on click.
  - These are not in `.noli-prototype/checks/outbound-allowed.json`: that gate traces the server processes, and search results can be any host.

### 11.2 Voice input (workstream VO)

**Decided by the owner.** Speech-to-text runs locally, as in Noli. T3 has a local engine, so the fork uses T3's. T3's cloud engines stay as an option.

What follows was read from the code. Voice was not exercised in the prototype, which ran without a microphone.

|               | T3, in the fork                                                                                                                                                                                                      | Noli                                                                                 |
| ------------- | -------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- | ------------------------------------------------------------------------------------ |
| Engine        | `transcribe-cpp` 0.4.1, shipped inside the app (`apps/server/package.json:82`, `scripts/build-desktop-artifact.ts:2476`)                                                                                             | The same engine, 0.3.0                                                               |
| Models        | 59 pinned files from Handy's set: Parakeet, Whisper, Moonshine, Canary and others. Each has a Hugging Face revision, a size and a SHA-256 (`apps/server/src/speech/catalog.json`, `SpeechModelStore.ts:125-147,312`) | Two Parakeet models, pinned the same way. Both are in T3's catalog as the same files |
| Default model | Parakeet Unified EN 0.6B, English only (`apps/server/src/speech/model.ts:29`)                                                                                                                                        | Parakeet TDT 0.6B v3, 25 languages                                                   |
| Where it runs | On the server of the environment the user picks in Voice settings; or Apple Speech on a Mac, on the device; or a cloud provider (`apps/web/src/speech/useEnvironmentSpeechInput.ts:117-150`)                         | Always on the device at the keyboard, even for a thread on another machine           |
| Cloud engines | OpenAI, xAI, OpenRouter and ElevenLabs, with the user's key (`packages/contracts/src/speech.ts:12`)                                                                                                                  | None                                                                                 |
| Systems       | macOS arm64 and x64, Windows x64, Linux x64 and arm64 with glibc (`apps/server/src/speech/platform.ts`)                                                                                                              | The desktop app                                                                      |

**To make it behave like Noli:**

- **This device by default.** Voice setup preselects the desktop's own server, so audio stays on the machine at the keyboard, including for a thread on another machine. Another machine or a cloud engine is a choice the user makes, never a default.
- **Noli's default model**, Parakeet TDT v3.
- **Model downloads** come from Hugging Face the first time a model is chosen, pinned and verified as they are now. Transcription itself needs no network. List Hugging Face among the destinations the fork reaches on user action.
- **Transcript clean-up** (`apps/server/src/textGeneration/TranscriptionPostProcessing.ts`) is a small model call and goes through the judge service of section 6.7.

**Read-aloud is a separate T3 feature with one problem.** Its engine library is downloaded at run time from a release of T3's own `audio.cpp` build (`packages/audio-cpp/src/runtime.ts:1-2,28`), pinned by SHA-256. Under section 5.7 it cannot come from there. Host the same pinned files in Noli's releases, or build them there. Until one of those is done, read-aloud is off. Speech-to-text does not depend on it.

### 11.3 Open VSX themes (issue #264)

Settings → Appearance → Add theme searches Open VSX and installs a VS Code color theme package, as upstream's v0.1.16 did. The prototype had removed it; it is restored with tighter traffic and package handling.

- **Device-local.** An install writes the browser's own theme library, as a JSON import does. It does not follow the user to desktop or another origin, and nothing is sent to an environment, local or over Mesh. The theme MCP tools publish environment themes and do not install from Open VSX; no command palette entry or keybinding, and provider adapters are not involved.
- **Network.** Only after the user types, picks a suggestion or presses Install, all from the renderer (fetch, and a worker for the package), none from the server:
  - Search: one `open-vsx.org/api/-/search` request, after a 350 ms pause, up to 8 results. Nothing is fetched per result.
  - Icons: `openvsx.eclipsecontent.org` for cards on screen, at most 3 at a time, cached for the dialog.
  - Install: `open-vsx.org/api/<ns>/<name>/<version>` for the license (cached for the dialog), then the package and its `.sha256` from `openvsx.eclipsecontent.org`.
  - Every request is checked against those two origins before it leaves and is sent with `redirect: "error"`, no credentials and no referrer, so a redirect to another host fails instead of being followed. Open VSX serves files from `/api/<ns>/<name>/<version>/file/<file>` by redirecting to `openvsx.eclipsecontent.org/<ns>/<name>/<version>/<file>`; Noli requests that address directly. If Open VSX moves its files, installs fail closed until the content origin in `apps/web/src/openVsxRegistry.ts` changes.
  - The desktop CSP already allows `https:` for `connect-src` and `blob:` for images; the web page sends no CSP that blocks it.
  - Like radio, these are not in `.noli-prototype/checks/outbound-allowed.json`, which traces the server processes.
- **Packages.** A worker downloads at most 20 MB, checks the SHA-256 (integrity, not publisher authenticity), and inflates only `package.json`, `package.nls.json`, the contributed color themes, their includes and their TextMate files, within per-file, total, ratio, include-depth and rule limits. Nothing in the package runs. Only the historical permissive licenses install, and the packaged manifest must name the picked release and license; other licenses are shown on the card and explained.
- **Provenance.** The library stores the registry, extension id and version on the collection. A theme file never carries it in or out, so a file reusing an `open-vsx:` collection id is not treated as an install: replacing it asks first.

## 12. What else in Noli is worth porting

Ranked. "T3 has" is from file names and a quick read, not a feature-by-feature comparison.

| #   | Item                                       | Why                                                                                                                  | Noli source                                                                                            | Fork state                                                                                                                                                                                                                                                                                                                                                                                                 |
| --- | ------------------------------------------ | -------------------------------------------------------------------------------------------------------------------- | ------------------------------------------------------------------------------------------------------ | ---------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| 1   | Performance rules and UI rules             | They cost nothing and decide how every item above is built                                                           | `PERFORMANCE.md`, `AGENTS.md`                                                                          | Done (M0): carried into `AGENTS.md` as Noli's rules                                                                                                                                                                                                                                                                                                                                                        |
| 2   | Editor and terminal SSH to paired machines | Open a workspace on another machine in VS Code or a terminal over Mesh, with no SSH keys and no addresses            | `crates/noli-server/src/ssh_proxy.rs`, `crates/noli-client/src/ssh.rs`, `app/src-tauri/src/editors.rs` | Client half in (`05063998b7`): SSH proxy, managed aliases, open in editor. Hardening, consent and an external terminal: workstream ES (M7)                                                                                                                                                                                                                                                                 |
| 3   | Skill management                           | Install from a file, directory, archive or URL; enable and disable; per machine                                      | `skill_install.rs`, `skill_operations.rs`, `docs/skills.md`                                            | Done (SK): Settings → Skills, `apps/server/src/skills/`, `apps/web/src/skills/`, nine bundled skills rewritten for the fork's tools; `docs/skills.md`. Installed skills stay per machine; `disabledSkills` follows the fleet                                                                                                                                                                               |
| 4   | Review and council roles                   | A second opinion from a different provider: `noli-reviewer`, `noli-council-1..3`                                     | `bundled_agents.rs`, `model_roles.rs`                                                                  | Agent side in (DL): `noli_model_roles`, `delegate_task{modelRole}`, the council and review-loop skills. Server-enforced read-only children, Noli's role fallbacks and UI actions: workstream RC (M7)                                                                                                                                                                                                       |
| 5   | Fleet usage, pricing, credit balances      | One usage view for all machines; cost; the "Save for later" and "Lowest cost" schedules need it                      | `replica/usage.rs` (782 lines), `pricing/`, `quota/`                                                   | Done (US): feed prices from signed model-data, including cache read and write prices, which price the ledger's cache tokens and seed the Usage page (models without a cache-read price stay unpriced there); provider credit balances; Save for later; a per-turn ledger in `fleet.sqlite` replicated as `fleet.usage` (per-machine Usage switch); Usage > Ledger with plan value. Lowest cost not shipped |
| 6   | Mesh extras                                | QR pairing hint (needed by mobile), presence and device kinds, machine or fleet scope for settings                   | `crates/noli-mesh/src/pairing_hint.rs`, `mesh_presence.rs` (527 lines), `noli_preferences.rs`          | Fleet scope for settings done (FS): about 40 more portable settings, client settings, per-machine targets, provenance and a Machines picker. Presence and device kinds: workstream PR (M7). Open: QR hint                                                                                                                                                                                                  |
| 7   | Context references between machines        | Read a thread on another machine with authority the target issues, without a tunnel                                  | `context_references.rs`, `context_resources.rs`                                                        | Done (TR): `apps/server/src/references/`, the helper's context endpoint, `noli_thread_read({referenceId})` with images, live grants on send and a status chip (`apps/web/src/references/`); `docs/internals/05_remote.md`                                                                                                                                                                                  |
| 8   | Linux packaging and the headless server    | Flatpak, `.deb`, a server archive and a user service                                                                 | `app/scripts/package-flatpak.ts`, `package-deb.ts`, `package-server.ts`, `headless-user-service.sh`    | AppImage, the headless server archive, its installer and the user service are in (HL). Flatpak and a headless `.deb`: workstream LP (M7)                                                                                                                                                                                                                                                                   |
| 9   | Voice                                      | Local speech-to-text as in Noli                                                                                      | `app/src-tauri/src/dictation.rs`, `dictation-models.json`                                              | Covered by upstream: the same local engine, Noli's models in its catalog, the desktop's own server preselected. Not ported further (section 11.2)                                                                                                                                                                                                                                                          |
| 10  | OS keychain for server secrets             | Section 5.3                                                                                                          | `crates/noli-server/src/secrets.rs`, `crates/noli-platform/src/credentials.rs`                         | Files                                                                                                                                                                                                                                                                                                                                                                                                      |
| 11  | Provider marks                             | Marks for Claude, Codex, DeepSeek, Qwen, Mistral and custom endpoints, with each owner's recolouring limits recorded | `packages/presentation/src/brand/provider-marks.ts`, `brand/LICENSE`                                   | T3 has its own provider icons                                                                                                                                                                                                                                                                                                                                                                              |

**Already in upstream; do not port:** snooze, archived threads, the message queue, the theme system and theme editor (Noli's Evergruv theme and Day and night mode are ported into it, workstream ST), project icons, diagnostics, terminals, open in editor, attachments, thread titles, commit messages, subagent views, worktrees, settling a thread on merge, machine load balancing.

**Not assessed:** `git_actions.rs` (guarded git changes), `elevation.rs`, `private_packages.rs`, `storage.rs`, `onboarding.rs`, and how the timeline folds a steer's reply (`packages/presentation/src/timeline/turn-presentation.ts`).

## 13. What is not ported

- `noli-forge`, Tasks and their approval journal (section 7).
- The gateway's request path: protocol translation, the execution engine, the ledger, native clients as inference workers (section 2).
- OMP and everything bound to it: the adapter, the managed OMP runtime, bridge updates, native settings sync, the advisor and tool-report consent (section 5.6).
- T3's Pi and ACP-registry drivers stay hidden (section 5.6).
- The Tauri shell, the WebKit runtime build and the Svelte UI.
- `noli-client-mobile` and the Noli wire protocol.
- Docker integration (design and mockups in issue #196): not started until the new Noli is a working MVP (owner, 2026-12-13).

## 14. Upstream sync

**The long-term plan is [UPSTREAM.md](./UPSTREAM.md):** taking every stable release within two days, the rules for resolving a merge, new upstream features, security fixes, making each release cheaper, and the work it adds to workstream UA (its section 11). It continues this section; where the two differ, it is the later one.

The prototype is 1,253 files away from v0.1.15 (+10,249, −224,349). A trial merge of upstream `main` at `be97dbc7`, 1,206 commits later, conflicted in 314 paths: 225 were upstream edits to files the fork deleted, and 89 were content conflicts with 180 hunks. That is the cost a careless merge pays, and the reason for the rules below.

- **Follow stable releases only.** Decided by the owner. Upstream's latest stable release is v0.1.15, published 2026-12-08, and it is the prototype's base. There is nothing to replay today. Upstream `main` and its nightlies (several a day, now at `v0.1.16-nightly`) are never merged. The first merge is v0.1.16 when it is released.
- **Rename upstream, then merge.** Keep three branches:
  1. `upstream-stable`: one commit per upstream stable tag, holding that tag's tree untouched. Import each tag with a shallow fetch; upstream's full history is about 1.7 GB and is not needed. The prototype's root commit `d37fa757` already holds v0.1.15's tree and is its first commit.
  2. `upstream-noli`: one commit per stable tag. Its tree is `scripts/rebrand.ts` (section 5.7) applied to that tag, and its parent is the previous such commit. The first one has no parent.
  3. The fork's own branch, `staging`, which merges `upstream-noli`.

  The merge base is then the previous renamed release, so the rename never conflicts with itself. Only real overlaps between upstream's changes and the fork's are left.

- **Starting point.** The first `upstream-noli` commit is the script applied to v0.1.15. The fork's first commit on top of it is the script applied to the prototype's tree; it also has the prototype's last commit as a parent, so the prototype's history stays reachable.
- **Deletions are in the rename.** The script deletes every path the fork removed (section 5.7, `REMOVED_PATHS`), so an upstream edit to a removed file never reaches a merge. A new upstream file that calls removed code shows up as a type error in the merge's audit. When the fork restores a removed file, take it off the list in the same commit.
- **Keep additions apart.** New directories: `apps/server/src/{mesh,fleet,accounts,routing,managedTools,references,skills,usageLedger}`, `apps/web/src/{mesh,radio,firstRun,references,skills,usageLedger}`. Each upstream file gets one call into fork code. The resolver of section 6.1 is one line in `Orchestrator.ts`.
- **Own storage.** A separate SQLite file for fork tables (section 5.5).
- **Contracts.** Prefer optional fields to new variants in shared schemas.
- **At each stable release:** import the tag, run the script, merge, run the audit below, release. Keep `git rerere` on.
- **Audit every merge (workstream UA).** Upstream adds telemetry events, relay dependencies and remote fetches continuously. A merge is not finished until three things pass in CI:
  1. The removal and rename gates (`.noli-prototype/checks/gate.mjs`).
  2. The identity check of section 5.7.
  3. An outbound capture of a scripted session (`.noli-prototype/checks/outbound.mjs`), compared with a checked-in list of allowed destinations. A new destination fails the merge until it is removed, or added to the list on purpose.
- **Noli's own branch flow.** Since 0.1.1, feature pull requests target `staging`, and CI runs on the promotion from `staging` to `main` (`noli:.github/workflows/ci.yml`). Read Noli from `staging`, not `main`. The fork uses the same flow, under the rules of section 18.

## 15. Spikes to run in M0

Each is small, and each can change a design above.

| Id  | Question                                                                                                                                                                                                               | Pass                                                                                                                                                                                                                                                                                                                                                                                            | If it fails                                                                                                             |
| --- | ---------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- | ----------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- | ----------------------------------------------------------------------------------------------------------------------- |
| S1  | Claude: one shared `CLAUDE_CONFIG_DIR` and a per-account `CLAUDE_CODE_OAUTH_TOKEN`                                                                                                                                     | Two accounts resume the same session; nothing is written to the Keychain; an expired token fails cleanly. Also try a subscription and an API key on one session: Noli drops signed thinking blocks across that line (`noli:crates/noli-gateway/src/provider/anthropic/replay.rs:196-212`)                                                                                                       | One home per account; switching Claude accounts replays history                                                         |
| S2  | Codex: `auth.json` with no refresh token in a shadow home                                                                                                                                                              | Sessions run; expiry is a classifiable failure; the app-server does not rewrite the file                                                                                                                                                                                                                                                                                                        | The refresher watches the file, or Codex accounts are not replicated                                                    |
| S3  | Withdrawn. It tested Windows named pipes, and Windows is not shipped (section 9)                                                                                                                                       |                                                                                                                                                                                                                                                                                                                                                                                                 |                                                                                                                         |
| S4  | `gh` and `glab` in private profiles written from the vault                                                                                                                                                             | No keyring or D-Bus use; the access-only profile works; the refresh profile rotates the GitLab token. Seen with fake tokens while writing it, to confirm with real ones: glab 1.138 stores tokens in the keyring unless told `--insecure-storage`, and its OAuth profile with no refresh token still asks the keyring on every call; gh 2.107 can issue expiring, refreshable github.com tokens | GitLab accounts are tokens only                                                                                         |
| S5  | Claude Agent SDK: change model inside a running turn                                                                                                                                                                   | The model changes without a restart                                                                                                                                                                                                                                                                                                                                                             | Prewalk stays at the turn boundary                                                                                      |
| S6  | The rebrand script: apply it to v0.1.15 and to the prototype's tree, then rehearse one merge with it against the newest nightly                                                                                        | The gates in `checks/gate.mjs` and the Mesh checks pass on the renamed tree; the rehearsal conflicts only where the fork changed the same code                                                                                                                                                                                                                                                  | Fix the mapping table; widen the deletion list                                                                          |
| S8  | Updater against a loopback feed, as Noli qualifies it: an older packaged build updates to a newer one on Linux x86-64 and on Apple-silicon macOS, helper inside                                                        | Each installs, relaunches and passes the health check; the helper still runs; an interrupted install shows the recovery notice                                                                                                                                                                                                                                                                  | Per-system fixes before M1 closes; `electron-updater` for macOS only                                                    |
| S9  | Antigravity, the two things Noli's real-account run did not cover: write an exported token file into a fresh profile on a second machine; and rewrite the access token in a profile while its client is running a turn | Sessions run on the second machine with nothing in the OS keyring; the running client picks up the new token, or fails in a way the server can resume from                                                                                                                                                                                                                                      | Renew only between turns and resume natively; if the second machine fails, Antigravity accounts are "This machine only" |
| S14 | Judge speed: one short classification through each harness, cold and with a session kept warm                                                                                                                          | The warm call answers in time to set effort before a turn starts                                                                                                                                                                                                                                                                                                                                | A managed API key serves the judge, or that harness's automatic features stay off                                       |
| S15 | Credential reach: from inside a tool call on each harness, print the environment and try to read the credential                                                                                                        | A table of what an agent can reach on each harness, and for how long                                                                                                                                                                                                                                                                                                                            | Nothing to fall back to: the table is the result, and section 6.8 is written from it                                    |

**Results.**

- **S6, run 2026-12-11: passed.** The renamed prototype tree installs with a frozen lockfile, typechecks in every package, keeps every translation, and is the same tree on a second run. The build, typecheck, removal and rename gates pass, and the Mesh checks pass: route, helper-stop on each side, revoke, pair. Nightly `v0.1.16-nightly.20261211.6081`, renamed and merged, conflicts in 138 paths (132 content, 6 upstream deletions of tests the fork trimmed), each one a file the fork changed; the trial merge without the rename conflicted in 314. Fixes the run forced: protect encoded data and patched-package versions from the rules, keep `patches/`, recompute the pnpmfile checksum, keep `scripts/check-identity.ts` out of the rename, and move `localAcp`'s client into `packages/provider-core` so the web bundle carries no test code.
- **S8, run 2026-12-12: passed on both systems** with `scripts/qualify-desktop-update.ts`: an older packaged build discovers a signed offer on a loopback feed, a real click installs it, it relaunches, the bundled server reports the new version, the journal resolves and an unsent draft comes back. Linux x86-64: 0.2.0 → 0.2.1 under Xvfb with no session bus, twice. Apple-silicon macOS: 0.0.0 → 0.2.0 on GitHub's `macos-latest` runner with unsigned bundles (allowed only under the qualification gate), the arm64 helper inside. `electron-updater` was not needed for macOS. Fixes the runs forced: the relaunch keeps the launch switches; macOS bundle trees are touched with Electron's asar handling off; Mesh sockets fall back to `/tmp` when macOS's temporary directory is too long for a socket address. The recovery notice after an interrupted install is covered by unit tests, not by these runs.
- **S1, run 2026-12-12 on two real Claude subscriptions and an API key: passed, and it breaks an assumption of section 6.2.** A session started on account A resumes on B and back on A with one shared `CLAUDE_CONFIG_DIR` and a per-account `CLAUDE_CODE_OAUTH_TOKEN`, and needs no flag to do it. A subscription and an API key share one session with thinking on, in both orders: signed thinking blocks are not rejected. A garbled token fails cleanly (exit 1, "API Error: 401"). An expired token fails cleanly in about a second (exit 1, assistant error `authentication_failed`, which the product reads as `auth`). Nothing reaches the OS credential store. **A renewal revokes the old access token at once:** a token replaced 11 minutes before its expiry answered "OAuth token revoked". So a running Claude session cannot keep its token until its turn ends; every renewal fails the turns running on the old token, here and on every machine holding a replicated copy, and section 6.2's "one refresh and one resume" must carry them.
- **S2, run 2026-12-12 on a real ChatGPT account: passed, one case left.** `codex exec`, `exec resume` and an app-server turn run from a shadow `auth.json` with no usable refresh token, and the app-server does not rewrite the file. The field must be present and empty: with `refresh_token` deleted, Codex reports "Not logged in". Left: expiry, after 2026-12-22.
- **S4, run 2026-12-12 on real GitHub and gitlab.com accounts: the profiles work; `glab` asks D-Bus anyway.** `gh` and `glab` work from access-only profiles written from the vault, and the refresh profile rotates the GitLab token pair. `gh` never touches D-Bus. `glab` 1.138 connects to the session bus on every call to a GitLab OAuth profile, `GLAB_USE_KEYRING=false` and the access-only profile included; it reaches only the dead socket of section 7 item 2, never the real bus, runs no `dbus` program and writes nothing to the runtime directory. The dead socket is the defence, not an extra. The github.com token from `gh`'s device flow does not expire; the gitlab.com OAuth token lasts two hours.
- **S9, run 2026-12-12 on a real Google account: passed on both machines.** On Linux, a fresh profile holding only the exported access token runs a turn and reads quotas, with nothing in the keyring. A token rewritten during a turn is not picked up: the client keeps the token it started with, so renewal happens between turns and the next turn relaunches. The ACP server reads the token file from `HOME` without `GEMINI_HOME`. On an Apple-silicon Mac, the same access-only token exported from the Linux vault reads quotas and runs a turn, leaves the login keychain unmodified with no new items, and is not rewritten. So Antigravity accounts replicate like the others; none is "This machine only" for this reason.
- **S15, run 2026-12-12: the table of section 6.8.** The spike's first run needed two fixes of its own: Codex needs the empty `refresh_token` of S2, and a label containing "no refresh token" counted as a refresh token.
- **S14, run 2026-12-12 on real accounts: passed warm on every harness; cold only on Claude.** One-word effort classification, 5 calls each, milliseconds to the finished answer (p50 / p90). Claude (Haiku): cold 627 / 904, warm 342 / 347. Codex (client default model): cold 3760 / 4201, warm 1635 / 1860. Antigravity (client default model): cold 4227 / 6576, warm 2553 / 3202. All 30 answers agreed. So section 6.7 item 3 is required, not an option: Codex and Antigravity judge only through a warm session, and a cold Codex or Antigravity call misses any deadline a turn can wait for. Deadlines from these (item 5): Claude 1 s, which covers even a cold call; Codex 2.5 s and Antigravity 4 s, each the warm p90 plus about a quarter.
- **OC-S1, run 2026-12-13 (OpenCode qualification, no account): what a managed OpenCode 2.5.1 needs.** The client runs from `@opencode/cli-<os>-<arch>` (the binary alone; the `@opencode/cli` wrapper has a postinstall script) against a loopback OpenAI-compatible mock in a private network namespace. `{env:NOLI_OC_KEY}` in a provider's `options.apiKey` reaches the endpoint as the bearer token. `OPENCODE_CONFIG_CONTENT` is honoured and outranks a repository's `opencode.json`; a config file in the managed `XDG_CONFIG_HOME` does not, and `OPENCODE_DISABLE_PROJECT_CONFIG=1` makes the client ignore the repository's file. Without switches it looks up `models.opencode.ai` at startup; with `OPENCODE_DISABLE_MODELS_FETCH`, `_CLAUDE_CODE`, `_FREE_MODELS`, `_PROJECT_CONFIG`, `_CHANNEL_DB` and `_AUTOUPDATE` it looks up nothing and dials nothing off the machine, but still probes loopback ports 1234, 11434 and 8000 (local model servers). Its shell tool inherits the key variable, so a custom endpoint's key is readable by the agent: the boundary of section 6.8.
- **OC live, run 2026-12-13 (OpenCode qualified).** In env a, Settings → About → Tools installed OpenCode 2.5.1, and Add provider → OpenCode added an endpoint account against Anthropic's OpenAI-compatible API through a loopback forwarder (its model list needs an `anthropic-version` header the form does not send; chat completions do not). A thread on `claude-haiku-5-5` read and edited a file, and its next turn recalled the edit. Sampling the client's sockets every 100 ms through the turn found only loopback peers: Noli, its own server and the endpoint. Two defects found and fixed: `BUN_BE_BUN` inherited from the host turned the Bun-compiled client into plain `bun`, so it is dropped from the launch environment; and a new thread whose pick is one account's instance (every OpenCode thread, or a Claude thread pinned to one account) failed to launch, because the old-pin repair read a first run before the thread was stored.

## 16. Decisions

**Decided by the owner on 2026-12-11:**

| Question                           | Answer                                                                                                                                                                                                                             |
| ---------------------------------- | ---------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| Harnesses                          | Claude Code, Codex and Antigravity, all managed. They are the ones that can be qualified against real subscriptions. Every other T3 driver stays in the code, hidden by the allowlist (section 5.6); no OMP                        |
| User-set binary and home paths     | Removed entirely                                                                                                                                                                                                                   |
| Import from existing harness homes | None                                                                                                                                                                                                                               |
| Mesh Core                          | Changed whenever the port needs it, on a dedicated branch, without asking                                                                                                                                                          |
| Releases                           | Published to `MelonSmasher/noli`                                                                                                                                                                                                   |
| Existing installs and fleets       | Clean installs. No importer and no in-place migration                                                                                                                                                                              |
| Base                               | Upstream's latest stable release. The prototype is already on it (v0.1.15)                                                                                                                                                         |
| Upstream                           | Merge at each stable release                                                                                                                                                                                                       |
| Account switching                  | Per turn, and seamless: a quiet notice and an automatic continuation on the next provider, never an error and a halt. Keeping work moving comes first                                                                              |
| Mobile                             | Based on T3's mobile app, outside this repository                                                                                                                                                                                  |
| Forge writes                       | No approval                                                                                                                                                                                                                        |
| Identity                           | Noli only, with credit only where required. Not to be asked again: when in doubt, it becomes Noli's                                                                                                                                |
| Antigravity sign-in                | Kept in this repository and adopted by the fork's driver (section 5.6)                                                                                                                                                             |
| Review gaps 1 to 6                 | Each is a workstream: JD, HL, VC, CS, DL and UA                                                                                                                                                                                    |
| Voice                              | Local speech-to-text as in Noli, on T3's engine. T3's cloud engines stay as an option                                                                                                                                              |
| Systems                            | Releases: macOS, Linux and Windows on both architectures, best effort. QA builds: macOS on Apple silicon and Linux on x86-64 (section 9)                                                                                           |
| How the work is run                | Fast and forward. Tests are written with each change and run in bulk at promotion, not per change                                                                                                                                  |
| Build caches                       | Kept from one train to the next (section 18.1)                                                                                                                                                                                     |
| OpenCode default model             | The endpoint's first listed model; no default-model field and no last-used memory (2026-12-13)                                                                                                                                     |
| Sharing beyond direct pairs        | Passes on through paired machines, per domain, along chains of signed `fleet.members` statements. Local pins and grants always win, and no machine takes over a lease from a holder it is not paired with (issue #203, 2026-12-14) |
| Pairing shares everything          | A new sync pairing of the owner's machines shares settings, accounts, sign-ins and usage, each machine granting for itself; a machine paired both ways is one machine with one key and one set of grants (issue #276, 2026-12-15)  |

**Assumed, not asked:**

- The updater reuses Noli's existing signing key (section 8.5).
- Workspace packages take the scope `@noli/`, the home directory is `~/.noli` and the command is `noli` (section 5.7).
- Antigravity's two Google Cloud sign-in methods are left out of the first version (section 5.6).
- Voice defaults to Noli's model, Parakeet TDT v3. Read-aloud stays off until its engine library is hosted or built in Noli's own releases (section 11.2).
- Until the cut-over nothing is tagged or released from the fork (section 18.3).
- `apps/marketing`, `apps/docs` and `docs/user` are deleted. `docs/internals` and `docs/operations` stay (section 18.2).

## 17. Gaps found on review

A review of this plan against both codebases, made after the decisions above.

**Gaps 1 to 6 are now workstreams**, by the owner's decision:

| #   | Gap                                                         | Workstream | Section |
| --- | ----------------------------------------------------------- | ---------- | ------- |
| 1   | Small model calls are slow through a vendor client          | JD         | 6.7     |
| 2   | Headless and remote machines have no install or update path | HL         | 8.4     |
| 3   | No ceiling on client versions (ceiling removed 2026-12-21)  | VC         | 5.4     |
| 4   | Credentials sit inside processes the agent controls         | CS         | 6.8     |
| 5   | More is lost with the gateway than section 13 says          | DL         | 6.9     |
| 6   | Upstream is not re-audited at each merge                    | UA         | 14      |

**Gaps 7 to 9 are workstreams of M6**, by the owner's decision of 2026-12-12 ("these are things that must come over"), with radio (RA):

| #   | Gap                                                                                                                               | Workstream |
| --- | --------------------------------------------------------------------------------------------------------------------------------- | ---------- |
| 7   | Thread references between machines                                                                                                | TR         |
| 8   | Skill installation and the bundled skills. The review and council roles, and the two skills that use them, moved to workstream DL | SK         |
| 9   | Usage and cost across the fleet                                                                                                   | US         |

**The rest of T3 stays, by the owner's decision of 2026-12-12.** This plan lists what to port from Noli and which harness drivers to remove; everything else the fork inherits stays as T3 ships it:

- Integrations with their own credentials, none of them managed or replicated by the fork's vault: Jira and Linear (`packages/issue-tracker-*`), 1Password (`packages/secret-provider-onepassword`), and four more source-control providers (Azure DevOps, Bitbucket, Forgejo, GitCafe).
- Features that reach third parties when used: cloud voice, speech-model downloads, the browser download.
- Product areas with no Noli counterpart: workflows, scheduled tasks, triage, device hosts.
- `apps/marketing` (108 files), `apps/docs` and `docs/` (92 files) describe T3's product under T3's name. The identity rule of section 5.7 means deleting the first and rewriting or dropping the others.

**Smaller items.** The owner decided several on 2026-12-12:

- **Repository cut-over: decided.** Noli's Rust and Tauri code is not archived; it lives on only in the history before the cut-over. At the cut-over the repository root is reorganized to represent the new codebase. `omp-noli` is the owner's. Still open: the website.
- **Version numbers.** Releases must be numbered above Noli 0.1.2 and independently of upstream's tags, or Noli's updater will not see them as newer.
- **First run: workstream FR (M6).** One guided sequence for Mesh sign-in, installing the provider clients (managed tools, section 5.4) and provider sign-in, designed together with the clients' install and sign-in screens it reuses.
- **Which settings are shared: workstream FS (M6).** As many settings as possible are fleet settings. For each one the owner chooses which machines receive the fleet value, and any machine can keep its own local value that overrides the fleet value; the setting shows which applies and where it comes from.
- **Licence notices for the Mesh helper.** Its release carries a notice inventory; the licences panel must show it.
- **Running elevated: decided, T3's behaviour.** The owner (2026-12-12): no Noli-specific rule. T3 does not refuse to run as root or elevated; it adapts where it must (the preview browser's sandbox and profile under root or sudo, `apps/server/src/cli/browser.ts:126-165`; Claude Code's own refusal of skipping permissions as root, `ClaudeAdapterV2.ts:455-457`). Noli's Windows refusal (`noli:crates/noli-server/src/elevation.rs`) is not ported.
- **Approvals in the timeline: decided.** The fork adopts T3's flow: T3's approval row stays in the timeline (`apps/web/src/components/chat/TimelinePendingApprovalRow.tsx`), and the Noli UI rule in `AGENTS.md` says so.
- **Vendors' terms: decided.** The fork replicates Antigravity sign-ins as it does Claude Code's and Codex's (section 6.2); no further action.

## 18. How the work is run

**Decided by the owner.** Development stays rapid and keeps moving forward. No time or CPU goes to running tests change by change. Tests are written with the change and run in bulk when a train of commits is promoted, as the Jira project did.

**During feature work:**

1. **Write the test with the change.** A change that needs a test carries it in the same commit. Writing it is not optional. Running it is deferred.
2. **Do not run tests.** No unit, integration or browser suite, and no single test file, per commit or per pull request. That holds for people, for agents and for CI. The fork's `AGENTS.md` says so in its "Verifying" section.
3. **Run only what is nearly free:** the formatter and linter on staged files (the existing hook, `vite.config.ts:171-174`), and a typecheck of the package that was touched. The Jira project also kept static analysis per merge and left the suites to the train.
4. **Do not stop to ask.** Where this plan records a decision or an assumption, follow it. Where it does not, choose the simpler option, write the choice down in the commit, and keep going.
5. **Spikes are the exception.** A spike exists to observe a result, so it is run when it is written (section 15).

**A train** is everything merged to `staging` since the last promotion.

**A promotion** takes one fixed commit of `staging` to `main` and runs everything on it at once:

- every test suite, and the typecheck and lint of the whole repository. Test suites run on Linux only, as upstream's CI runs them. Builds cover macOS, Windows and Linux; every other system's leg formats, lints, typechecks, builds and checks the built app's identity. Decided 2026-12-16 (owner); the Windows build is not wired yet;
- the Mesh end-to-end checks (`.noli-prototype/checks/mesh-api.mjs`);
- the audit of section 14: removal gates, identity check, outbound capture;
- for a release, the updater qualification of section 8.1.

**So that a promotion never stops the work:**

- Cut the promotion from a fixed commit, on its own branch. Merges to `staging` continue and belong to the next train. Noli holds `staging` while a promotion runs (`noli:README.md:109`); the fork does not.
- A failing promotion blocks only the promotion. Fix forward: the fix lands on the promotion branch and on `staging`. Do not back a train out unless no fix is in sight.
- Find the cause by bisecting the train with the one failing test, not by re-running suites.
- Keep a train small enough to bisect in minutes. Promote at the end of each milestone step, and sooner when a train grows.
- **Browser-test flakes.** Most web browser-test failures in promotions 16 to 20 were files that failed to import ("Failed to fetch dynamically imported module") and passed alone. A Chromium NetLog found the cause: Chrome aborts every in-flight request, loopback included, when any interface on the host changes address (`ERR_NETWORK_CHANGED`). This machine's containers add and remove veth interfaces several times a second. The promotion therefore runs packages that drive Chromium in their own network namespace, with loopback only, the same uid and no capabilities (`.noli-prototype/run-tests.sh`). A browser test file that still fails is rerun once, alone. A file that fails again, or any unit-test failure, keeps the promotion red. Every rerun file is named in the promotion's summary, so a flake is never hidden, and a file that keeps appearing there is a bug to fix. Decided 2026-12-12; the owner can revert it.

**The first promotion has a backlog.** The tests of features the prototype removed do not typecheck today, and no suite has been run on the fork (section 5.1). Clearing that is part of workstream B, and it is the first train.

**What this costs, accepted:** a defect is found at promotion, not at the commit that made it. Small trains and one-test bisection are what keep that cheap.

### 18.1 Caches survive between trains

**Decided by the owner.** Build caches are kept from one train to the next. A promotion must not start cold.

**What is cached:**

| Cache                            | Where                                                                                                                                                                                                                            | Keyed by                   |
| -------------------------------- | -------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- | -------------------------- |
| Package store                    | pnpm's store                                                                                                                                                                                                                     | `pnpm-lock.yaml`           |
| Task results                     | The `vp run` task cache. Upstream runs `vp run test:cached` and reads a private remote cache the fork has no access to (`base:.github/actions/setup-ci-deps/action.yml`). Script caching is off today (`vite.config.ts:105-106`) | Each task's inputs         |
| Test modules                     | `node_modules/.vitest-cache`                                                                                                                                                                                                     | Lockfile, then newest      |
| Type information                 | `*.tsbuildinfo`                                                                                                                                                                                                                  | The package's sources      |
| Electron and its packaging tools | `~/.cache/electron`, electron-builder's tool cache                                                                                                                                                                               | Their versions             |
| Browser for browser tests        | `~/.cache/ms-playwright`                                                                                                                                                                                                         | Its version                |
| Mesh helper                      | `mesh/staged/`                                                                                                                                                                                                                   | `mesh/mesh-core.lock.json` |
| Native resource monitor          | Its Rust `target/`                                                                                                                                                                                                               | Its `Cargo.lock`           |

**Run promotions on the owner's two machines.** They are the systems QA builds cover (section 9). On a machine that is not wiped, every cache above is a directory that is simply still there for the next train. It also means a promotion qualifies on the real machines. Use them as self-hosted runners, or run the promotion as one local script. Only promotion branches of this repository may run there, never a pull request from a fork. The release-signing job stays on a hosted runner, because it needs the protected signing environment (section 8.5).

**If a hosted runner is used anyway**, two rules keep the caches alive:

- **Roll the key forward.** Save each cache as `<name>-<inputs>-<run id>` and restore by the prefix `<name>-<inputs>-`. A fixed key is saved once and never refreshed. Noli lost three to four hours per run to exactly that before it changed its WebKit cache this way (`noli:.github/workflows/desktop-artifacts.yml:148-149`), and upstream keys its test-module cache the same way (`base:.github/workflows/ci.yml:543-547`).
- **Save from `main`.** A branch can restore only its own caches and those of the default branch. That is GitHub's rule, stated here from its documentation and not re-checked. So after each promotion merges, one run on `main` saves the caches the next promotion branch will read.

**On every development machine:** one package store and one cache root shared by all worktrees, at a path that does not change between sessions. Reuse worktrees; do not create and delete one per task.

**Turn the task cache on for the bulk run.** With task results cached, a promotion re-runs only the packages whose inputs changed since the last train. Everything else is a cache hit. This is what makes "run everything" cheap.

### 18.2 Other ways to keep the pace

**Less to build and test:**

1. **Delete first.** In M0, remove the seven driver packages (about 53,000 lines), the two mobile apps (3,029 files), the marketing site (`apps/marketing`), and the docs site with the user docs it renders (`apps/docs`, `docs/user`) before anything else. Keep `docs/internals` and `docs/operations`: `AGENTS.md` depends on them, and the rename covers them. Every later typecheck, lint, test run and merge gets smaller. Then rename. Then build.
2. **Delete the tests of removed features; do not repair them.** They account for the roughly 765 type errors in section 5.1.
3. **Two systems in CI, not five** (section 9).
4. **Keep upstream's sharding and path gating** at promotion: eight server shards, two web shards, and a job that skips suites a train cannot have touched (`base:.github/workflows/ci.yml:23,409-485`).

**Less waiting on the owner:**

5. **One sitting for everything only the owner can do.** The real-account steps of spikes S1, S2, S9 and S15 and the signing secrets are prepared in advance so that each is one link and one paste.
6. **Keep signed-in qualification profiles** for the three harnesses on the owner's machines, readable by the owner only. A promotion can then check against real accounts without a new sign-in each time. The Antigravity thread worked this way.
7. **Review the train, not the commit.** A review looks at a promotion's whole diff, once.

**Less rework:**

8. **Land the seams first.** One early commit adds, as typed stubs with no behaviour: the resolver call in `Orchestrator.ts` (section 6.1), the account and policy contract types, and the fleet journal's domain interface. Lanes behind a seam then run in parallel without editing the same lines.
9. **One owner per hot file per train.** `apps/server/src/orchestration-v2/Orchestrator.ts` (18,891 lines), `packages/contracts/src/settings.ts` and `vite.config.ts` are where parallel work collides.
10. **Wrap before rewriting.** Noli's sign-in workers are plain JavaScript (`claude.mjs`, `codex.mjs`, `antigravity.mjs`), and their sign-in, export, import and refresh halves need only Node built-ins; `claude.mjs` loads the Claude SDK for inference alone. Call those halves as they are, behind a thin service. Rewrite them into this codebase's style later, if ever. The Antigravity copy already passes its 24 tests from this repository.
11. **Let Noli's code be the judge of the ports.** Generate fixed test vectors once from Noli's Rust for credential sealing, journal signatures, the update manifest and the account scheduler, and commit them as fixtures. A port is right when it reproduces them.
12. **One harness end to end before three.** Take Claude Code through accounts, replication and fallback first. Codex and Antigravity then follow a path that is already known to work.
13. **Move into the fork as soon as it can hold you.** Once M3 works on Linux for Claude Code and Codex, do the rest of the port from inside it. Daily use finds what no suite does.
14. **Rehearse upstream merges on a schedule.** A scheduled job merges the newest nightly into a throwaway branch and reports the conflicts. The real merge of a stable release is then already understood.

### 18.3 Until the cut-over

`staging` is the fork's train and replaces today's `main` at the cut-over (section 17). Until then `main` and the latest release are still today's Noli:

- **Branch names.** Feature branches have no required prefix; pull requests target `staging`, and until the cut-over a promotion into `main` happens only when the owner asks. Section 14's upstream branches are `upstream-stable` and `upstream-noli`.
- **Never push directly to `main` or `staging`.** Changes reach them through pull requests.
- **No tag and no release.** Installed Noli apps ask GitHub for this repository's latest release (section 8.1). Nothing is tagged or released from the fork until the owner says so. The updater is qualified against a loopback feed (spike S8).
- **Never run against the live Noli's data.** After the rename the fork's default home is `~/.noli`, where the installed Noli keeps its data. Every development run names its own `--base-dir` and sources `.noli-prototype/env.sh`. The refusal to open a Noli 0.1.x data directory lands with the rename, not after it.

**Subagent profiles.** `.omp/agents/` holds three, each pinned to an Anthropic model: `noli-mapper` (read-only mapping), `noli-collector` (read-only fact collection) and `noli-builder` (one assigned change, no commits). Use them where the built-in subagents are not available.
