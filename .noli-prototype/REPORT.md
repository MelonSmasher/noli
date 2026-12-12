# Noli Mesh as the only remote route of a T3 Code fork: prototype report

An unofficial prototype fork of T3 Code v0.1.15 (`pingdotgg/t3code@4a68c841`, 2026-12-07). It is not affiliated with, endorsed by or maintained by T3 Tools, Inc.

"A" is the controlling environment (`noli-t3-a`), "B" the one being controlled (`noli-t3-b`). Each has its own T3 home and its own helper state under `.noli-prototype/envs/`.

## Verdict

**Yes, Mesh fits as the only remote route.** T3's whole remote surface is ordinary HTTP and WebSocket against one origin with a bearer session. The unmodified helper supplies an authenticated byte stream in each direction, so two small adapters carry T3's existing traffic unchanged:

- **Server side:** a Unix ingress socket attached to T3's existing HTTP server. The helper's preface names the controller, and that identity is the only one trusted.
- **Client side:** one loopback port per paired server on the controlling machine; every connection to it becomes one helper dial. T3's client code sees a normal loopback backend.

The helper needed no change. Mesh is about 2,330 new lines. The cost of keeping the fork is the removal, not Mesh (see Upkeep).

## What was checked

| Done criterion                                          | Result                                                                                                                                                                                                                                                                                                                                       |
| ------------------------------------------------------- | -------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| Server and desktop build and run on this machine        | Web, server and desktop build (6/6 tasks). The server ran as two environments. The desktop app ran from the build output on a virtual display, not as a packaged AppImage.                                                                                                                                                                   |
| Two environments pair over Mesh                         | Both pairing screens showed the same 11 emoji; B approved, A confirmed, B appeared as an environment on A.                                                                                                                                                                                                                                   |
| Open a thread on the other, run a turn, watch it stream | From A's web client and from the desktop app: project added on B, thread opened, 24 paragraphs arrived progressively over 6.8 to 7.1 s. The agent was a local ACP test agent, so no provider was involved.                                                                                                                                   |
| Stopping the helper drops the connection                | A's helper stopped: open WebSocket closed in 1 to 2 ms where I timed it, the route answered 409 until the server restarted the helper (7 s). B's helper stopped: A's socket closed in five of six runs (4 and 5 ms in the two I timed); in the first run it had not closed after 4 s. A's UI showed B as not connected 65 ms after the stop. |
| Revoking the grant refuses it                           | A's next route was refused with the helper's text "the paired server refused this device; pair with it again", the old route was reset, B's session for A was gone, and A's UI showed B as not connected.                                                                                                                                    |
| No Connect, cloudflared or SSH path reachable           | Directories gone, no such dependency in any manifest or the lockfile, no source match, no CLI command, no page. The server listens on 127.0.0.1 only.                                                                                                                                                                                        |
| Outbound capture                                        | The fork's own processes opened no connection off this machine. Everything else is listed below.                                                                                                                                                                                                                                             |

The session mapping has no second code: A's helper-authenticated stream asks B for a session, and B issues one for subject `mesh:<controller id>`. That session is refused on B's loopback listener, B's own local token is refused on the Mesh ingress, and a Mesh controller gets 404 for B's web app, sign-in, session management and MCP OAuth, and 401 for B's Mesh management.

## Diffstat against v0.1.15

1,253 files changed, 10,249 insertions, 224,349 deletions (20 added, 768 deleted, 464 modified, 1 renamed).

| Area                        | Files | Added | Deleted | What                                                                          |
| --------------------------- | ----- | ----- | ------- | ----------------------------------------------------------------------------- |
| `apps/server`               | 261   | 1,865 | 53,135  | Connect, relay, telemetry, feedback, guest shares, update checks out; Mesh in |
| `apps/web`                  | 325   | 872   | 41,210  | Account sign-in, Connect, SSH and pairing UI out; Mesh panel in               |
| `infra`                     | 209   | 0     | 40,128  | Hosted relay and task cache                                                   |
| `scripts`                   | 118   | 80    | 22,757  | Release, mobile and relay scripts; rename plugin in                           |
| Root files                  | 5     | 4,818 | 17,618  | Mostly `pnpm-lock.yaml` (4,805 / 17,248)                                      |
| `apps/desktop`              | 94    | 202   | 12,641  | SSH environments, auto-update                                                 |
| `packages/client-runtime`   | 85    | 203   | 11,116  | Relay and remote route kinds                                                  |
| Repo config                 | 48    | 3     | 11,099  | `.github` workflows, `.env.example`                                           |
| `packages/ssh`              | 12    | 0     | 6,046   | Whole package                                                                 |
| `packages/contracts`        | 29    | 170   | 3,309   |                                                                               |
| `packages/shared`           | 35    | 151   | 3,116   |                                                                               |
| `packages/tailscale`        | 5     | 0     | 1,337   | Whole package                                                                 |
| Provider and forge packages | 20    | 17    | 483     | Feedback hooks, registry icons                                                |
| `packaging`                 | 5     | 0     | 354     | AUR packaging                                                                 |
| `mesh`                      | 2     | 1,868 | 0       | Helper lock (1,493 lines, a copy of Noli's) and staging script                |

The Mesh code itself: `apps/server/src/mesh/` (8 files, 1,175 lines), `apps/server/src/cli/mesh.ts` (228), `packages/contracts/src/mesh.ts` (100), `packages/shared/src/meshComparison.ts` (93), `apps/web/src/mesh/` (94), `MeshSettings.tsx` (230), plus seams in `EnvironmentAuth.ts`, `server.ts`, `binCli.ts` and `apps/web/src/connection/platform.ts`.

The rename is one build plugin, `scripts/lib/product-name.ts` (36 lines), not a source rename. Upstream spells "T3 Code" 773 times in 321 product source files; renaming them in source would conflict with nearly every upstream change.

## T3 features that stopped working

- **With Connect gone:** the hosted web app, phone access, T3 account sign-in, device approval, guest share links, public webhook URLs for scheduled tasks (they are loopback-only now), and agent-activity publishing to other devices.
- **With SSH gone:** adding a machine by SSH, starting its server over SSH, SSH port forwards, opening a remote folder in an editor over Remote-SSH, and SSH device hosts (simulators on a remote Mac).
- **With the Tailscale route and LAN pairing gone:** exposing the server through `tailscale serve`, pairing links and codes for other devices, and any listener off loopback.
- **With call-home gone:** desktop auto-update, the npm launcher's self-update, "update available" notices for agent CLIs, the remote model manifest, browsing the ACP Registry (ACP agents now come only from a local command), feedback upload and product analytics.
- **T3's own linked environments** are kept but only accept loopback addresses, so they no longer link two machines.
- **The mobile apps** are out of the workspace and have no route.

## Upkeep

Upstream `main` was 1,206 commits past v0.1.15 four days after the tag. Merged once in a throwaway worktree (removed afterwards):

|                                   | Paths | By area                                                                                                                     |
| --------------------------------- | ----- | --------------------------------------------------------------------------------------------------------------------------- |
| Fork deleted, upstream changed    | 225   | infra 61, server 59, scripts 35, web 31, desktop 13, client-runtime 9, .github 8, ssh 4, tailscale 3, shared 1, contracts 1 |
| Both changed (180 conflict hunks) | 89    | server 35, web 21, desktop 12, client-runtime 12, root files 4, contracts 3, scripts 1, provider-muse 1                     |
| Merged cleanly                    | 2,290 |                                                                                                                             |

The 225 are mechanical (keep the deletion) but each can hide a new caller of removed code. The 89 include every file where the removal cut into shared code: `server.ts`, `ws.ts`, `EnvironmentAuth.ts`, `auth/http.ts`, `settings.ts`, the client connection registry, `CommandPalette.tsx`. Mesh's own files did not conflict; its seams in `server.ts`, `EnvironmentAuth.ts`, `binCli.ts` and `settingsSearch.ts` did, because the removal touched the same files.

## What still calls out, and what was not verified

Two captures with `strace` on every process each server or the desktop app started, from a cold start, through one turn and two minutes idle. Full list: `.noli-prototype/evidence/outbound-destinations.json` (2,335 rows), summary in `outbound-summary.txt`.

| Process                                     | Destination                                                                                                              | Why                                                                     |
| ------------------------------------------- | ------------------------------------------------------------------------------------------------------------------------ | ----------------------------------------------------------------------- |
| T3 server (Node), desktop main and renderer | none off this machine                                                                                                    |                                                                         |
| Electron's network thread                   | `2001:4860:4860::8888` port 443, 4 `connect()` calls; 3 logged as "network unreachable", the fourth's result was cut off | Likely Chromium's IPv6 reachability probe; I did not confirm that       |
| Helper                                      | `controlplane.tailscale.com` TCP 443, 80 and 53                                                                          | Tailscale control plane                                                 |
| Helper                                      | one Tailscale DERP relay, TCP 443                                                                                        | Tailscale relay                                                         |
| Helper                                      | UDP 3478 to 52 to 54 addresses                                                                                           | STUN                                                                    |
| Helper                                      | the LAN gateway, UDP 5351 and 1900, and `239.255.255.250:1900`                                                           | Port-mapping probes                                                     |
| Helper                                      | UDP to several hundred addresses                                                                                         | WireGuard endpoint candidates of the devices on your tailnet            |
| `gh` (first capture only)                   | `api.github.com:443`                                                                                                     | T3's source-control status probe (`GitHubSourceControlProvider.ts:209`) |
| `glab` (first capture only)                 | the GitLab host configured on the test machine, port 443                                                                 | Same probe for GitLab (`GitLabSourceControlProvider.ts:154`)            |

Not exercised, so not verified:

- **Provider traffic.** The test agent makes no network calls. A real agent CLI, and T3's usage-limit lookups for a signed-in provider (`apps/server/src/usage/UsageLimitSources.ts`), were not run.
- **Automatic Git fetch.** Kept on purpose. `automaticGitFetchInterval` defaults to 30 s and fetches the remotes of projects being viewed (`apps/server/src/vcs/VcsStatusBroadcaster.ts:984`); the test project has no remote. Automatic pull (`defaultAutoPull`) is off by default.
- **On explicit user action:** updating an agent CLI looks up its latest version (npm registry, `releases.openai.com`, `downloads.claude.ai`, Antigravity and fx release hosts); speech models download from Hugging Face; the agent browser downloads Chrome from `storage.googleapis.com`; cloud speech calls OpenRouter or ElevenLabs; MCP server icons are fetched from the configured servers; the radio, once enabled in Settings and used, is fetched by the client (not the server) from its preset stream hosts (`stream.nightride.fm`, `stream.radioparadise.com`, `stream.surfernetwork.com`, `kexp.streamguys1.com`, `fluxfm.streamabc.net`, `media01.gamingnow.net:8010`) or any HTTPS stream picked from search, searches `de1.api.radio-browser.info` and up to 3 `*.api.radio-browser.info` mirrors, reads now-playing from `stream.nightride.fm/status-json.xsl` and `media01.gamingnow.net:8010/status-json.xsl`, and looks up artist links at `itunes.apple.com` and `musicbrainz.org` (PORT-PLAN §11.1).
- **Tests.** I did not run the fork's test suites. Test files for removed features do not typecheck (server 374 errors, client-runtime 330, shared 20, desktop 17, contracts 14, web about 10).
- **Packaging.** No AppImage was built. `scripts/build-desktop-artifact.ts` has 7 type errors and does not package the helper.
- **Other locales.** Translations are keyed by a hash of the English text; I only looked at English.

Known gaps in the prototype:

- A paired controller gets T3's standard client scopes minus access management. That includes terminals, files and tunnelling to the server's loopback ports. Mesh's role is not mapped to narrower T3 scopes.
- The desktop app stores the route's credential through the OS keyring. Without one, the paired machine never connects there (the web client is unaffected). I ran the desktop with a private D-Bus session and keyring.
- A controller learns of a revocation only when it next dials; its Mesh panel still lists the server until then.
- The client polls: Mesh status every 5 s, every 2 s while the Mesh panel is open, and it re-opens each route every 20 s.
- The helper holds one TCP listener on all interfaces (`0.0.0.0:<port>`). The installed Noli helper has one too. It gave no answer to a plain HTTP request; I did not find out what it serves.
- 608 standalone "T3" mentions remain in product source (for example "T3 thread" in agent instructions), as do the `t3` command name, `T3CODE_*` variables and `~/.t3`.
- Admin policy keys for Connect, telemetry and updates remain in the schema and do nothing. "No remote clients" now keeps Mesh off.

## Out of scope: where each would attach

| Item                     | Where in T3's code                                                                                                                                       |
| ------------------------ | -------------------------------------------------------------------------------------------------------------------------------------------------------- |
| Multi-account switching  | Provider instances: `packages/contracts/src/providerInstance.ts`, `apps/server/src/provider/ProviderRegistry.ts`                                         |
| Fallback routing         | Instance and model choice at run start: `apps/server/src/orchestration-v2/RunExecutionService.ts`, `ProviderSessionManager.ts`                           |
| Auto effort              | Where a turn's model options are resolved, in `RunExecutionService.ts`                                                                                   |
| Prewalk                  | Before the provider turn starts: `RunExecutionService.ts` and `packages/provider-core/src/server/runtimeInstructions.ts`                                 |
| Fleet sync               | `apps/server/src/serverSettings.ts`, carried over the helper's context ingress, which `MeshIngress.ts` does not use yet                                  |
| Forge approvals          | `apps/server/src/mcp/toolkits/pullRequests/` and `apps/server/src/mcp/McpToolAccess.ts`                                                                  |
| Linked environments      | `apps/server/src/peer/PeerLinks.ts`, pointed at a `MeshForward` port with a Mesh session                                                                 |
| Mobile apps              | `apps/mobile` (in the tree, out of the workspace); needs the helper as a library and a Mesh target in `packages/client-runtime/src/connection/`          |
| macOS and Windows builds | `mesh/stage-helper.ts` already maps those targets; `scripts/build-desktop-artifact.ts` must ship the helper; `MeshPaths.ts` needs named pipes on Windows |
| Upstream sync            | The merge above; `scripts/lib/product-name.ts` keeps the rename out of it                                                                                |

## Side effects of running it

- **Tailnet:** every environment's helper enrols as its own tailnet device.
- **Other Noli nodes on the tailnet** show up in the Mesh panel with Pair buttons.
- **Your own tools:** T3 runs `gh`, `glab`, `git` and similar with your login-shell environment, so they use your real configuration and may rewrite their own config files.
- Nothing here was independently reviewed.

## Running it

```sh
cd <this checkout>
node mesh/stage-helper.ts   # once: fetches and verifies the pinned helper
source .noli-prototype/env.sh
node apps/server/dist/bin.mjs serve --base-dir "$PWD/.noli-prototype/envs/a" --port 3811 "$PWD/.noli-prototype/envs/a-work"
node apps/server/dist/bin.mjs serve --base-dir "$PWD/.noli-prototype/envs/b" --port 3812 "$PWD/.noli-prototype/envs/b-work"
```

Open the "Pairing URL" each prints, then Settings > Environments, and pair the two. `node apps/server/dist/bin.mjs mesh --help` lists the terminal commands. The check scripts are in `.noli-prototype/checks`; their evidence files (captures, screenshots) name private hosts and are not in the repository.
