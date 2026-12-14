# Upstream feature decisions

One line per upstream feature (UPSTREAM.md section 5): keep, drop or adapt, and why. A decision made once is not made again at the next release. Features that upstream builds where Noli already has its own (section 8) are recorded here too.

Format: `- <tag> \`<commit>\` <upstream title>: **keep** | **drop** | **adapt**. <why, one sentence; for adapt, what changes>`

## v0.1.16

- v0.1.16 `b3afee694` dictation cleans English transcripts with the Hex cleanup tagger: **keep**. Local voice feature, no T3 service.
- v0.1.16 `a7abd4520` mobile: machine icons in the Chats environment filter: **drop**. Mobile apps only.
- v0.1.16 `bf17d66c6` prewarm the speech model on mic intent: **keep**. Local voice feature.
- v0.1.16 `9e3d84f81` mobile: usage charts with provider totals: **drop**. Mobile apps only.
- v0.1.16 `ed478ae0a` mobile: attachment photos inside the composer: **drop**. Mobile apps only.
- v0.1.16 `0eba1f173` mobile: T3 Connect sign-in on the welcome screen: **drop**. Mobile only, and T3's service.
- v0.1.16 `c85d66e70` comment editors use the in-place stop and level bars: **keep**. Local voice UI.
- v0.1.16 `50631219d` quote selected lines in the composer and highlight them in chat: **keep**. No Noli subsystem involved.
- v0.1.16 `1e53a999a` reorder queued messages, stop a turn with Esc, show input and output tokens: **keep**. Web part kept; mobile part dropped with the apps.
- v0.1.16 `a76626422` dictation uploads PCM16 in 100 ms chunks: **keep**. Local voice feature.
- v0.1.16 `249c01bb1` mobile: progressive blur under iOS top bars: **drop**. Mobile apps only.
- v0.1.16 `f301016c7` thread pop-outs open files, diffs and the terminal in their own window: **keep**. Desktop window feature.
- v0.1.16 `90e275a07` pasting a pull request URL into pull request search opens it: **keep**. No Noli subsystem involved.
- v0.1.16 `c9412447f` background compaction for Pi and OpenCode 1.x: **drop**. Pi and OpenCode are removed harnesses.
- v0.1.16 `e941ec9f4` mobile: project filter in Issues view: **drop**. Mobile apps only.
- v0.1.16 `9780455a8` change a thread's provider and model with `thread configure`: **adapt**. The CLI must name accounts or "Any account" instances and go through the account resolver, never a raw harness id.
- v0.1.16 `36697b504` find text in the terminal with Cmd+F: **keep**.
- v0.1.16 `357270ad7` diff panel opens on the scope you picked last: **keep**.
- v0.1.16 `62de746ee` claude: prepare compaction on a fork and switch between turns: **keep**. Harness behaviour inside the managed home.
- v0.1.16 `ca5eaf2f3` open a chat file link in the thread's diff from its right-click menu: **keep**. Sits beside the Mesh file-link opener.
- v0.1.16 `b06748386` codex: a Labs switch for native background compaction: **keep**. Labs switch, per machine.
- v0.1.16 `7479caa6b` telemetry tells apart why pull_request_create fails: **drop**. Telemetry is removed.
- v0.1.16 `945f7001e` drop a thread on a project folder to move it there: **keep**.
- v0.1.16 `9aa0cd88c` analytics for late background waits: **drop**. Analytics is removed.
- v0.1.16 `5769aab5f` make GPT-6.3 Astra the Codex default: **adapt**. The default model is the user's or fleet's selection, not upstream's constant; Noli's text-generation default keeps its own model.
- v0.1.16 `b335e59b2` Save and Send in the citation comment editor: **keep**.
- v0.1.16 `cb2627f04` keybinding command to cite selected text: **keep**.
- v0.1.16 `048060a11` thread menus show keyboard shortcuts: **keep**.
- v0.1.16 `54bf99c63` thread group headings count threads with a pull request: **keep**.
- v0.1.16 `221c0da51` launched threads can wake their caller when done: **keep**. Fits delegation; children still go through the account resolver.
- v0.1.16 `0244187c6` a pending approval shows as one card: **adapt**. Decisions belong in the message dock; the card in the timeline becomes read-only and the approval stays in the dock.
- v0.1.16 `ce4877b74` an empty Scheduled tasks page offers example tasks: **keep**.
- v0.1.16 `11271e692` approve a pull request from its header in two clicks: **keep**. It acts through the forge account bound to the host (M5).
- v0.1.16 `348bf5c2d` mobile-nitro: Agents rows form a tree: **drop**. Mobile apps only.
- v0.1.16 `1e37ea4d8` zero-token gate scripts and trimmed MCP and prompt payloads: **keep**. Agent context budget re-measured at the merge.
- v0.1.16 `1efd5421a` mobile: voice settings on one short screen: **drop**. Mobile apps only.
- v0.1.16 `25c460d63` web: voice settings show the essentials, rest under Advanced: **keep**.
- v0.1.16 `3c490b591` docs site layout: **drop**. The docs site is removed.
- v0.1.16 `b68218e5e` mic joins send and becomes stop: **keep**.
- v0.1.16 `ec00ae175` agent recordings glide the cursor and cut to short clips: **keep**.
- v0.1.16 `6c60e210c` tab complete on by default, moved to Settings > Threads: **keep**.
- v0.1.16 `337024ecf` new desktop installs can sign in to T3 Connect first: **drop**. T3's service.
- v0.1.16 `f19f5594b` turn off an agent's MCP server from its sign-in notice: **keep**. MCP servers are Noli settings (portable); turning one off writes that setting.
- v0.1.16 `5f21365ee` mobile: Space accepts the suggested next prompt: **drop**. Mobile apps only.
- v0.1.16 `7eb91c3ad` linked environments are always on, out of Labs: **adapt**. Linked environments come from Mesh pairing; no T3 Connect route.
- v0.1.16 `74e789756` configure or restore a custom frontend from the command palette: **keep**. Desktop developer feature.
- v0.1.16 `0923c4409` scheduled tasks compact while the cache is warm: **keep**.
- v0.1.16 `c3f945a90` relay: alert on database CPU and Hyperdrive clients: **drop**. T3's relay service.
- v0.1.16 `db982ed7f` subagents panel, inspector parity, lineage side panel: **keep**. Web part; mobile part dropped.
- v0.1.16 `194c0fba6` labs: pop threads out into their own desktop windows: **keep**. Stays in Labs.
- v0.1.16 `076b92f61` pin thread groups, right-click menu: **keep**.
- v0.1.16 `7198bdf27` desktop: load a custom frontend from a build folder or Vite: **keep**. Desktop developer feature; must not bypass Noli's updater.
- v0.1.16 `755b2db10` external MCP clients can force-stop stuck runs: **keep**. Guarded by the existing MCP scopes.
- v0.1.16 `9f9880954` hide the Repositories section from the thread details menu: **keep**.
- v0.1.16 `3520bf5c4` pair directly over T3 Connect: **drop**. T3's service; Mesh does pairing.
- v0.1.16 `5c90723ab` page `runs()` and `workflow list` past 500 runs: **keep**.
- v0.1.16 `60e30d523` EXPERIMENTAL group related threads across projects and machines: **adapt**. "Machines" means Mesh-paired machines; stays experimental.
- v0.1.16 `c91e94830` add a provider straight from the model picker: **adapt**. It opens Noli's account sign-in (Provider > Sign in), never a manual instance.
- v0.1.16 `3e503945c` mobile-nitro: math, keyboard, @ for other projects: **drop**. Mobile apps only.
- v0.1.16 `29426f3f6` show Input when a background wait needs the user: **keep**.
- v0.1.16 (merge) large uploads only on routes the server reaches directly (`isDirectUploadConnection`, `isDirectRouteRequest`): **keep**. A Mesh route is a direct WireGuard path through a loopback forward, which is what upstream's "loopback and Tailscale routes it reaches itself" means, so Mesh gets the full upload cap.
- v0.1.16 (merge) session-key-bound pairing codes, DPoP renewal, relay discovery, Tailscale Serve publishing, boot service and server self-update: **drop**. They extend pairing, Connect and updater paths that Noli Mesh and the Noli updater replace.
