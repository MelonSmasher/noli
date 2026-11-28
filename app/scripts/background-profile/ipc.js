// Synthetic Tauri IPC backend + renderer instrumentation for profiling the
// production Noli SvelteKit build in plain Chromium (Playwright addInitScript).
//
// Configure before load with `window.__NOLI_FIXTURE__ = { replies, older, ... }`
// or URL query (?replies=500&older=60&seed=7&pageSize=100&snapshotCap=0&md=1).
//   replies     reply pairs (user prompt + agent turn) in the thread snapshot
//   older       extra reply pairs only reachable via "Load earlier messages"
//   pageSize    timeline items per `threads.history` page (core default 100)
//   snapshotCap 0 = put every reply pair's items in the snapshot (default).
//               >0 caps snapshot items (core caps at MAX_HISTORY_PAGE = 500);
//               the remainder becomes older history pages.
//   seed        deterministic content generator seed
//   md          1 = MutationObserver counts Markdown HTML installs (default 1)
//   toolLines   maximum lines of each historical tool output (default 30)
//   agents      deterministic child count (or SubagentInfo[] via __NOLI_FIXTURE__)
//   liveAgents  running children whose progress changes on each roster tick
//   childHistoryKb approximate serialized history KiB; every 53rd child is 5x
// Visual checks may also pass, via `__NOLI_FIXTURE__` only:
//   threads              { [id]: { title, items, approval?, activity? } } extra threads with exact timeline items
//   forgeApprovalInputs  ForgeApprovalInput[] published in ServerInfo (pending approvals dock in the composer)
//   forges               ForgeConnection[] published in ServerInfo (configured forge origins and accounts)
//   projects             override the shell project list, including []
//   remoteProjects       override the remote machine's project list (default: `projects`)
//   empty                publish empty inboxes on every machine for startup qualification
//   agents               SubagentInfo[] displayed in the conversation and session toolbar
//   repository           { forge, host, path } the workspace's forge remote: messages gain
//                        forge links (and render again) once its Git state arrives
//   gitDelay             milliseconds before a workspace Git read answers, as a real one takes
(() => {
  "use strict";
  if (window.__noliPerf) return;

  // ---------------------------------------------------------------------------
  // Configuration
  // ---------------------------------------------------------------------------
  const query = new URLSearchParams(location.search);
  const num = (key, fallback) => (query.has(key) ? Number(query.get(key)) : fallback);
  const fixture = Object.assign({
    replies: num("replies", 100),
    older: num("older", 60),
    pageSize: num("pageSize", 100),
    snapshotCap: num("snapshotCap", 0),
    seed: num("seed", 7),
    md: num("md", 1) !== 0,
    toolLines: num("toolLines", 30),
    agents: num("agents", 0),
    liveAgents: num("liveAgents", 0),
    childHistoryKb: num("childHistoryKb", 475),
    childFullReread: num("childFullReread", 0) !== 0,
    childPersistEveryEvent: num("childPersistEveryEvent", 0) !== 0,
    childPersistEveryTransition: num("childPersistEveryTransition", 0) !== 0,
  }, window.__NOLI_FIXTURE__ || {});

  const MACHINE = "local";
  const PROJECT = "proj-noli";
  const THREAD = "thread-long";
  const BINDING = "binding-1";
  const T0 = Date.UTC(2026, 8, 1, 9, 0, 0);

  // Histories are generated a page at a time, like a separate server: retaining
  // every synthetic transcript in this renderer would contaminate heap profiles.
  const childCount = Array.isArray(fixture.agents) ? 0 : Math.max(0, Math.floor(fixture.agents));
  const liveChildren = Math.min(childCount, Math.max(0, Math.floor(fixture.liveAgents)));
  const childIds = Array.from({ length: childCount }, (_, i) => `child-${String(i + 1).padStart(4, "0")}`);
  const childIndex = new Map(childIds.map((id, i) => [id, i]));
  const childReads = new Map();
  const childAppends = new Map();
  const childStats = { outputCalls: 0, outputBytes: 0, rosterReads: 0, rosterTicks: 0, events: 0, appendedSpans: 0, appendedBytes: 0, seededHistories: 0, seededBytes: 0, lifecycleEvents: 0, lifecycleStarted: 0, lifecycleFinished: 0, lifecycleChildren: 0 };
  let childTimer = null, rosterTimer = null, lifecycleTimer = null, progressTimer = null, lifecycleCursor = 0;
  let lifecycleActive = [];
  const lifecycleSeen = new Set();
  const generatedAgents = childIds.map((id, i) => ({
    id, agent: `Worker ${i + 1}`, kind: "sub", parent_id: "main", status: i < liveChildren ? "running" : "completed",
    state: i < liveChildren ? "running" : "terminated", live: i < liveChildren, streaming: false,
    task: `Inspect deterministic slice ${i + 1}`, description: `Qualification child ${i + 1}`,
    created_at: T0 + i * 1000, last_activity: T0 + i * 1000, duration_ms: 120000, tokens: 12000, cost: 0.12, tool_count: 40,
    current_tool: i < liveChildren ? "read" : null, model: "anthropic/claude-sonnet-4",
  }));
  if (!Array.isArray(fixture.agents)) fixture.agents = childCount ? [
    { id: "main", agent: "Main", kind: "main", parent_id: null, status: "running", state: "running", live: true, duration_ms: 0, tokens: 0, cost: 0, tool_count: 0 },
    ...generatedAgents,
  ] : [];
  const initialChildSpans = id => Math.max(1, Math.ceil(fixture.childHistoryKb * 1024 * ((childIndex.get(id) + 1) % 53 === 0 ? 5 : 1) / 600));
  function childSpan(id, index) {
    const initial = initialChildSpans(id);
    const prefix = index < initial ? `Child ${id} entry ${index}: ` : `Child ${id} update ${index - initial + 1}: `;
    const text = prefix + "deterministic inspection result with bounded output. ".repeat(12).slice(0, 480 - prefix.length);
    return { text, id: `${id}:${index}`, role: index === 0 ? "user" : "assistant", tool: null, created_ms: T0 + index * 1000 };
  }
  function childOutput(id, offset) {
    if (!childIndex.has(id)) return { agent_id: id, text: "", spans: [], next_offset: null };
    const total = initialChildSpans(id) + (childAppends.get(id) ?? 0);
    const end = offset == null ? total : Math.min(total, Math.max(0, offset));
    const start = Math.max(0, end - 200), spans = [], text = [];
    let at = 0;
    for (let i = start; i < end; i++) {
      const part = childSpan(id, i);
      spans.push({ id: part.id, role: part.role, tool: part.tool, created_ms: part.created_ms, start: at, end: at + part.text.length });
      text.push(part.text); at += part.text.length + 1;
    }
    return { agent_id: id, text: text.join("\n"), spans, next_offset: start || null };
  }
  function tickRoster() {
    childStats.rosterTicks++;
    for (let i = 0; i < liveChildren; i++) {
      const agent = generatedAgents[i];
      agent.duration_ms += 1000; agent.tokens += 31; agent.cost += 0.0001;
      agent.last_activity += 1000; agent.current_tool = childStats.rosterTicks % 2 ? "bash" : "read";
    }
  }
  const children = {
    fullRead: fixture.childFullReread,
    persistEveryEvent: fixture.childPersistEveryEvent,
    persistEveryTransition: fixture.childPersistEveryTransition,
    tickRoster,
    startRoster() { if (liveChildren && rosterTimer === null) rosterTimer = setInterval(tickRoster, 1000); },
    stopRoster() { clearInterval(rosterTimer); rosterTimer = null; },
    tick() {
      for (const id of childIds.slice(0, liveChildren)) {
        const index = initialChildSpans(id) + (childAppends.get(id) ?? 0);
        childAppends.set(id, (childAppends.get(id) ?? 0) + 1);
        childStats.appendedSpans++; childStats.appendedBytes += new TextEncoder().encode(JSON.stringify(childSpan(id, index))).byteLength;
        window.__noliPerf.live({ event: "child_history_changed", binding_id: BINDING, agent_id: id });
        childStats.events++;
      }
    },
    start({ everyMs = 3000 } = {}) { this.stop(); this.startRoster(); childTimer = setInterval(() => this.tick(), everyMs); },
    stop() { clearInterval(childTimer); childTimer = null; clearInterval(progressTimer); progressTimer = null; },
    // Like OMP's progress events as the server publishes them: only the rows
    // that changed (`subagents_changed`), several times a second.
    startProgress({ hz = 10 } = {}) {
      clearInterval(progressTimer);
      progressTimer = setInterval(() => {
        tickRoster();
        window.__noliPerf.live({ event: "subagents_changed", agents: generatedAgents.slice(0, liveChildren).map(agent => ({ ...agent })) });
      }, 1000 / hz);
    },
    tickLifecycle() {
      const available = generatedAgents.length - liveChildren;
      if (!available) return;
      for (const index of lifecycleActive) {
        Object.assign(generatedAgents[index], { status: "completed", state: "terminated", live: false, current_tool: null });
        childStats.lifecycleFinished++;
      }
      lifecycleActive = [];
      for (let i = 0; i < Math.min(40, available); i++) {
        const index = liveChildren + lifecycleCursor++ % available;
        Object.assign(generatedAgents[index], { status: "running", state: "running", live: true, current_tool: "read" });
        lifecycleActive.push(index); lifecycleSeen.add(index); childStats.lifecycleStarted++;
      }
      childStats.lifecycleChildren = lifecycleSeen.size;
      childStats.lifecycleEvents++;
      window.__noliPerf.live({ event: "subagents", agents: fixture.agents.map(agent => ({ ...agent })) });
    },
    startLifecycle({ everyMs = 1000 } = {}) { this.stopLifecycle(); this.startRoster(); lifecycleTimer = setInterval(() => this.tickLifecycle(), everyMs); },
    stopLifecycle() { clearInterval(lifecycleTimer); lifecycleTimer = null; },
    stats() { return { ...childStats, outputByAgent: Object.fromEntries([...childReads].map(([id, row]) => [id, { ...row }])) }; },
    // Seed the legacy-sized on-disk shape before selecting the parent. This
    // deliberately bypasses product retention: hydration must never read pages.
    async seedCache() {
      const db = await new Promise((resolve, reject) => {
        const request = indexedDB.open("noli-thread-cache");
        request.onsuccess = () => resolve(request.result); request.onerror = () => reject(request.error);
      });
      const key = `${MACHINE}/${THREAD}#${BINDING}`;
      const put = (store, key, value) => new Promise((resolve, reject) => {
        const tx = db.transaction(store, "readwrite"); tx.objectStore(store).put(value, key);
        tx.oncomplete = resolve; tx.onerror = tx.onabort = () => reject(tx.error);
      });
      try {
        await put("children", key, { roster: { agents: fixture.agents, capabilities: {}, definitions: [], discovery: { detail: "", pending: [], restored: [], status: "none" } }, agents: fixture.agents, transitions: {} });
        for (const id of childIds) {
          const pages = []; let offset;
          do { const page = childOutput(id, offset); pages.unshift(page); offset = page.next_offset; } while (offset !== null);
          const value = { pages, submissions: [] };
          childStats.seededBytes += new TextEncoder().encode(JSON.stringify(value)).byteLength;
          await put("child-histories", [key, id], value); childStats.seededHistories++;
        }
      } finally { db.close(); }
      return this.stats();
    },
  };

  // ---------------------------------------------------------------------------
  // Deterministic content
  // ---------------------------------------------------------------------------
  function rng(seed) {
    let a = seed >>> 0;
    return () => {
      a = (a + 0x6d2b79f5) >>> 0;
      let t = a;
      t = Math.imul(t ^ (t >>> 15), t | 1);
      t ^= t + Math.imul(t ^ (t >>> 7), t | 61);
      return ((t ^ (t >>> 14)) >>> 0) / 4294967296;
    };
  }
  const R = rng(fixture.seed);
  const pick = (list) => list[Math.floor(R() * list.length)];
  const int = (lo, hi) => lo + Math.floor(R() * (hi - lo + 1));
  const chance = (p) => R() < p;

  const SENTENCES = [
    "The timeline store rebuilds every row whenever a live delta arrives, so the cost scales with history length.",
    "I traced the regression to the derived row list being recomputed on each scroll event.",
    "Windowing should keep the DOM bounded while preserving the scroll anchor when older pages are prepended.",
    "The server caps the initial snapshot at five hundred items and serves older pages on demand.",
    "Code blocks are highlighted synchronously during the Markdown render, which dominates the first paint.",
    "We should measure with the production build because the dev server injects HMR and inspector overhead.",
    "Keep the composer responsive while a reply streams; input latency is the first thing users notice.",
    "The anchor drift test compares the first visible row offset before and after the prepend.",
    "This keeps the reactive graph shallow so unrelated rows never re-render.",
    "Tool calls collapse into the activity drawer, so they cost little until expanded.",
    "I updated the migration to backfill the binding id for legacy rows.",
    "The previous approach leaked an observer per mounted message; the new one shares a single instance.",
    "Large tables wrap horizontally inside the message column rather than widening the layout.",
    "Images in prompts are rendered as thumbnails and open in a modal preview on click.",
    "After the change, the long task count during open dropped noticeably in local profiling.",
    "Let me double-check the edge case where the user scrolls while a page is still loading.",
    "Rust side: the history query walks the index backwards and stops at the page boundary.",
    "The flake was caused by a race between the stream snapshot and the mark-read command.",
  ];
  const WORDS = ["store", "timeline", "row", "anchor", "snapshot", "binding", "cursor", "draft", "stream", "render", "layout", "markdown", "parser", "virtual", "window", "offset", "height", "cache", "effect", "derived"];
  const FILES = ["app/src/lib/store.svelte.ts", "app/src/lib/components/ThreadView.svelte", "crates/noli-core/src/history.rs", "crates/noli-server/src/streams.rs", "app/src/lib/activity.ts", "app/src/lib/markdown.ts", "crates/noli-client/src/pool.rs", "app/scripts/package-server.ts"];

  const paragraph = (n = int(1, 4)) => Array.from({ length: n }, () => pick(SENTENCES)).join(" ");
  const ident = () => pick(WORDS) + pick(WORDS).replace(/^./, (c) => c.toUpperCase());

  function tsCode(lines) {
    const out = [`export function ${ident()}(items: TimelineItem[], limit = ${int(10, 500)}): Row[] {`];
    while (out.length < lines - 1) {
      const kind = int(0, 5);
      if (kind === 0) out.push(`  const ${ident()} = items.filter((item) => item.on_path && item.binding_id === binding);`);
      else if (kind === 1) out.push(`  if (${ident()}.length > limit) return rows.slice(-limit); // keep the newest window`);
      else if (kind === 2) out.push(`  for (const [index, row] of rows.entries()) heights.set(row.id, measure(row, index));`);
      else if (kind === 3) out.push(`  // ${pick(SENTENCES)}`);
      else if (kind === 4) out.push(`  await tick(); scroller.scrollTop += anchor.offsetTop - before; // ${int(1, 99)}px`);
      else out.push(`  const ${ident()}: Map<string, number> = new Map(); let total = ${int(0, 4096)};`);
    }
    out.push("}");
    return out.join("\n");
  }
  function rustCode(lines) {
    const out = [`pub fn ${pick(WORDS)}_${pick(WORDS)}(conn: &Connection, thread: ThreadId, before: Option<Cursor>) -> Result<HistoryPage> {`];
    while (out.length < lines - 1) {
      const kind = int(0, 4);
      if (kind === 0) out.push(`    let mut stmt = conn.prepare_cached("SELECT id, body FROM timeline WHERE thread_id = ?1 AND position < ?2 ORDER BY position DESC LIMIT ?3")?;`);
      else if (kind === 1) out.push(`    let ${pick(WORDS)} = before.map(Cursor::decode).transpose()?.unwrap_or(Cursor::MAX);`);
      else if (kind === 2) out.push(`    // ${pick(SENTENCES)}`);
      else if (kind === 3) out.push(`    items.extend(rows.into_iter().map(TimelineItem::try_from).collect::<Result<Vec<_>>>()?);`);
      else out.push(`    ensure!(items.len() <= MAX_HISTORY_PAGE as usize, "page overflow: {}", items.len());`);
    }
    out.push("}");
    return out.join("\n");
  }
  function bashCode(lines) {
    const out = ["set -euo pipefail"];
    while (out.length < lines) {
      const kind = int(0, 4);
      if (kind === 0) out.push(`cargo test -p noli-${pick(["core", "server", "client", "wire"])} -- --nocapture ${pick(WORDS)}`);
      else if (kind === 1) out.push(`bun run --cwd app build && du -sh app/build/_app/immutable/*`);
      else if (kind === 2) out.push(`# ${pick(SENTENCES)}`);
      else if (kind === 3) out.push(`rg -n '${pick(WORDS)}' ${pick(FILES)} | head -${int(5, 40)}`);
      else out.push(`git log --oneline -n ${int(3, 20)} -- ${pick(FILES)}`);
    }
    return out.join("\n");
  }
  function codeBlock() {
    const lines = int(5, 60);
    const lang = pick(["ts", "ts", "rust", "rust", "bash"]);
    const body = lang === "ts" ? tsCode(lines) : lang === "rust" ? rustCode(lines) : bashCode(lines);
    return "```" + lang + "\n" + body + "\n```";
  }
  function table() {
    const cols = int(3, 5);
    const head = ["Scenario", "Before (ms)", "After (ms)", "Rows", "Notes"].slice(0, cols);
    const rows = Array.from({ length: int(3, 9) }, () => [
      pick(["open", "scroll", "prepend", "typing", "navigate", "stream"]) + " " + int(100, 2000),
      String(int(5, 2500)), String(int(2, 800)), String(int(10, 5000)), pick(["stable", "regressed", "improved", "within noise"]),
    ].slice(0, cols));
    return [`| ${head.join(" | ")} |`, `| ${head.map(() => "---").join(" | ")} |`, ...rows.map((r) => `| ${r.join(" | ")} |`)].join("\n");
  }
  function list() {
    const ordered = chance(0.4);
    return Array.from({ length: int(2, 7) }, (_, i) => `${ordered ? `${i + 1}.` : "-"} ${pick(SENTENCES)}${chance(0.3) ? ` See \`${pick(FILES)}\`.` : ""}`).join("\n");
  }
  function assistantMarkdown(index) {
    const parts = [`**Reply #${index}.** ${paragraph(int(1, 3))}`];
    const sections = int(1, 5);
    for (let s = 0; s < sections; s++) {
      const kind = R();
      if (kind < 0.35) parts.push(codeBlock());
      else if (kind < 0.5) parts.push(table());
      else if (kind < 0.7) parts.push(list());
      else if (kind < 0.8) parts.push(`### ${pick(WORDS)} ${pick(WORDS)}\n\n${paragraph()}`);
      else parts.push(paragraph());
    }
    if (chance(0.2)) parts.push(`> ${pick(SENTENCES)}`);
    return parts.join("\n\n");
  }
  function userText(index) {
    const lead = `(#${index}) ${paragraph(int(1, 2))}`;
    if (chance(0.15)) return `${lead}\n\n${codeBlock()}`;
    if (chance(0.2)) return `${lead} Check \`${pick(FILES)}\` and \`${ident()}\`.`;
    return lead;
  }

  // Tiny real PNGs (generated, base64 without data URL prefix).
  const PNG_A = "iVBORw0KGgoAAAANSUhEUgAAAKAAAABkCAIAAACO1KzYAAAC6UlEQVR4nO3XMa3mMBBF4R9Aqq0CwABSbWUABpDqVQFgAKm2CgADcLVVABhAqlcFgAEEyOsjn36lPdLH4Gpm7nw+X5+hCcwggAVEkMAKNpDBDg5QQAUnaOACN+jgAeN0DdiAnWAn2BXtivYGe4MtWZYsW7Qt+n9+k34NTWAGASwgggRWsIEMdnCAAio4QQMXuEEHDzBgA3aCnWBXtCvaG+wNtmRZsmzRtmjfpPebFIYmMIMAFhBBAivYQAY7OEABFZyggQvcoIMHGLABO8FOsCvaFe0N9gZbsixZtmhbtG/S+036PTSBGQSwgAgSWMEGMtjBAQqo4AQNXOAGHTzAgA3YCXaCXdGuaG+wN9iSZcmyRduifZPeb1IamsAMAlhABAmsYAMZ7OAABVRwggYucIMOHmDABuwEO8GuaFe0N9gbbMmyZNmibdG+Se836WtoAjMIYAERJLCCDWSwgwMUUMEJGrjADTp4gAEbsBPsBLuiXdHeYG+wJcuSZYu2Rfsmvd+kPDSBGQSwgAgSWMEGMtjBAQqo4AQNXOAGHTzAgA3YCXaCXdGuaG+wN9iSZcmyRduifZPeb9KfoQnMIIAFRJDACjaQwQ4OUEAFJ2jgAjfo4AEGbMBOsBPsinZFe4O9wZYsS5Yt2hbtm/R+k8rQBGYQwAIiSGAFG8hgBwcooIITNHCBG3TwAAM2YCfYCXZFu6K9wd5gS5YlyxZti/ZNer9Jf4cmMIMAFhBBAivYQAY7OEABFZyggQvcoIMHGLABO8FOsCvaFe0N9gZbsixZtmhbtG/S+01qQxOYQQALiCCBFWwggx0coIAKTtDABW7QwQMM2ICdYCfYFe2K9gZ7gy1ZlixbtC3aN+n9Jn0PTWAGASwgggRWsIEMdnCAAio4QQMXuEEHDzBgA3aCnWBXtCvaG+wNtmRZsmzRtmjfpPeb1IcmMIMAFhBBAivYQAY7OEABFZyggQvcoIMHGLABO8FOsCu6/qsr+gdqKCJmTpzqyQAAAABJRU5ErkJggg==";
  const PNG_B = "iVBORw0KGgoAAAANSUhEUgAAAHgAAAB4CAIAAAC2BqGFAAABY0lEQVR4nO3WsQnDUAxAQc/k2pNkTs+UOVJkAhcy4nGQWvAfJznHeX0e/b739ehn/r/DIcQ7UIQWunWaiBaaaP86nA43ev3HysdQ6JY4ooVuiSNa6JY4oiuhq4K2zRdaaKKTq+10CN0SR7TQLXFEC90SR7TQLXFEC90SR7TQLXHjoqsP2zZfaKGJTq620yF0SxzRQrfEES10SxzRQrfEES10SxzRQrfEjYuuPmzbfKGFJjq52k6H0C1xRAvdEke00C1xRAvdEke00C1xRAvdEjcuuvqwbfOFFpro5Go7HUK3xBEtdEsc0UK3xBEtdEsc0UK3xBEtdEvcuOjqw7bNF1poopOr7XQI3RJHtNAtcUQL3RJHtNAtcUQL3RJHtNAtceOiqw/bNl9ooYlOrrbTIXRLHNFCt8QRLXRLHNFCt8QRLXRLHNFCt8SNi64+bNt8oYUmOrnaTofQLXFEC90Sdw7P/wGVf35Ik3g/GQAAAABJRU5ErkJggg==";

  // ---------------------------------------------------------------------------
  // Timeline fixture
  // ---------------------------------------------------------------------------
  let itemSeq = 0;
  function item(index, turn, body, minuteOffset, entry = true) {
    const id = `item-${String(++itemSeq).padStart(6, "0")}`;
    return {
      id, binding_id: BINDING, on_path: true, turn_id: `turn-${index}`,
      entry_id: entry ? `entry-${id}` : null,
      created_ms: T0 + index * 180_000 + minuteOffset * 1000,
      body,
    };
  }
  function toolCall(index, n) {
    const name = pick(["read", "grep", "bash", "edit", "find", "lsp"]);
    const path = pick(FILES);
    const args = name === "bash" ? { command: `cargo test -p noli-${pick(["core", "server", "client"])} ${pick(WORDS)}` }
      : name === "grep" ? { pattern: pick(WORDS), path }
      : name === "edit" ? { path, edits: [{ old: `let ${ident()} = 1;`, new: `let ${ident()} = 2;` }] }
      : { path, offset: int(1, 400), limit: int(20, 200) };
    const out = Array.from({ length: int(3, fixture.toolLines) }, (_, i) => `${path}:${int(1, 900)}: ${pick(SENTENCES).slice(0, int(30, 100))}`).join("\n");
    return { type: "tool_call", call_id: `call-${index}-${n}-${itemSeq}`, name, intent: `${name === "bash" ? "Running" : "Inspecting"} ${pick(WORDS)} ${pick(WORDS)}`, arguments: args, result: { is_error: chance(0.05), text: out } };
  }
  function replyPair(index) {
    const items = [];
    const images = chance(0.08) ? Array.from({ length: int(1, 2) }, (_, k) => ({ name: `screenshot-${index}-${k}.png`, mime_type: "image/png", data: k % 2 ? PNG_B : PNG_A })) : [];
    items.push(item(index, index, { kind: "prompt", delivery: "prompt", state: "sent", text: userText(index), ...(images.length ? { images } : {}) }, 0));
    if (chance(0.55)) {
      const blocks = [];
      if (chance(0.4)) blocks.push({ type: "thinking", text: paragraph(int(2, 5)) });
      const tools = int(1, 4);
      for (let n = 0; n < tools; n++) blocks.push(toolCall(index, n));
      items.push(item(index, index, { kind: "assistant", aborted: false, blocks, model: "anthropic/claude-sonnet-4", usage: null }, 10));
    }
    if (chance(0.12)) items.push(item(index, index, { kind: "bash", command: `bun run --cwd app check`, exit_code: chance(0.8) ? 0 : 1, output: bashCode(int(3, 15)) }, 20));
    const final = [{ type: "text", text: assistantMarkdown(index) }];
    if (chance(0.05)) final.push({ type: "image", mime_type: "image/png", data: PNG_B });
    items.push(item(index, index, {
      kind: "assistant", aborted: false, blocks: final, model: "anthropic/claude-sonnet-4",
      usage: { input: int(2000, 90000), output: int(100, 4000), total: int(3000, 95000), cost: Math.round(R() * 5000) / 10000 },
    }, 40));
    if (chance(0.04)) items.push(item(index, index, { kind: "attachment", attachment_id: `att-${index}`, name: pick(["profile.json", "trace.zip", "report.pdf", "build.log"]), size: int(800, 4_000_000), caption: chance(0.5) ? "Captured during the run" : null }, 50));
    items.push(item(index, index, { kind: "turn_ended", end: "completed", retryable: false }, 60, false));
    return items;
  }

  // The long-thread shape of issue #326, measured from a real integrator
  // thread (counts and sizes only, never its content): 2,848 on-path items in
  // 154 turns; the current turn has 862 items and two earlier turns about 500
  // each. Items: 2,213 assistant (4,240 blocks: 2,940 tool calls whose results
  // average 1.4 KB, up to 55 KB, and arguments 0.6 KB; 1,135 thinking blocks
  // of 0.66 KB; 161 text replies of 1.5 KB, 55 of them in the current turn;
  // 4 images), 399 markers (half short, half 4 KB system notices), 154
  // prompts (128 steer, 21 prompt, 5 follow-up; 0.44 KB, up to 42 KB), 77
  // answered inputs of 7.7 KB (68 forge approvals, which join the work log,
  // here 7.7 KB notes that group the same way; 9 questions), 4 compactions
  // and 1 attachment. Runs of work-log entries between prose: median 5,
  // longest 329, 300 and 175; the newest run ends the thread. Prompt images
  // (18, 6 MB) are represented by small PNGs.
  function sized(chars) {
    const out = [];
    let length = 0;
    while (length < chars) { const s = pick(SENTENCES); out.push(s); length += s.length + 1; }
    return out.join(" ").slice(0, chars);
  }
  function toolOutput(path, chars) {
    const lines = [];
    let length = 0;
    while (length < chars) { const line = `${path}:${int(1, 900)}: ${pick(SENTENCES).slice(0, int(30, 110))}`; lines.push(line); length += line.length + 1; }
    return lines.join("\n").slice(0, chars);
  }
  const resultChars = () => { const r = R(); return r < 0.88 ? int(150, 1400) : r < 0.985 ? int(1500, 6000) : int(15000, 55000); };
  function integratorTool(id, withResult = true) {
    const name = pick(["read", "grep", "bash", "edit", "edit", "find", "write"]);
    const path = pick(FILES);
    const args = name === "bash" ? { command: `${bashCode(int(2, 6)).replaceAll("\n", " && ")}` }
      : name === "edit" || name === "write" ? { path, input: tsCode(int(4, 14)) }
      : { path, pattern: pick(WORDS), offset: int(1, 400) };
    return { type: "tool_call", call_id: id, name, intent: `${name === "bash" ? "Running" : "Inspecting"} ${pick(WORDS)} ${pick(WORDS)}`, arguments: args, ...(withResult ? { result: { is_error: chance(0.04), text: toolOutput(path, resultChars()) } } : {}) };
  }
  function integratorAssistant(prose) {
    const blocks = [];
    if (chance(0.513)) blocks.push({ type: "thinking", text: sized(int(250, 1100)) });
    if (prose) blocks.push({ type: "text", text: assistantMarkdown(itemSeq).slice(0, int(600, 2600)) });
    else {
      const r = R();
      const tools = r < 0.76 ? 1 : r < 0.93 ? 2 : r < 0.98 ? 3 : int(4, 6);
      for (let n = 0; n < tools; n++) blocks.push(integratorTool(`call-i${itemSeq}-${n}`));
      if (chance(0.002)) blocks.push({ type: "image", mime_type: "image/png", data: PNG_B });
    }
    return { kind: "assistant", aborted: false, blocks, model: "anthropic/claude-opus-4", response_id: null };
  }
  /** `prose`: chance of a text reply per item; the last `quiet` items have none. */
  function integratorTurn(index, size, { last = false, prose = 0, quiet = 0 } = {}) {
    const r = R();
    const delivery = index === 1 || r < 0.136 ? "prompt" : r < 0.168 ? "follow_up" : "steer";
    const chars = chance(0.01) ? int(20000, 42000) : int(60, 900);
    const images = chance(0.06) ? Array.from({ length: int(1, 3) }, (_, k) => ({ name: `screenshot-${index}-${k}.png`, mime_type: "image/png", data: k % 2 ? PNG_B : PNG_A })) : [];
    const items = [item(index, index, { kind: "prompt", delivery, state: "sent", text: `(#${index}) ${sized(chars)}`, ...(images.length ? { images } : {}) }, 0)];
    for (let n = 1; n < size; n++) {
      const final = !last && n === size - 1;
      const k = R();
      const body = final ? integratorAssistant(true)
        : k < 0.8215 ? integratorAssistant(n < size - quiet && chance(prose))
        : k < 0.9696 ? { kind: "marker", text: chance(0.5) ? "Thinking: xhigh" : `<system-notice>\n${toolOutput(pick(FILES), int(2500, 6000))}\n</system-notice>` }
        : k < 0.9978 ? (chance(0.12) && n < size - quiet
          ? { kind: "input", request_id: `request-${index}-${n}`, title: "Choose the next step", state: "answered", answer: "Continue", prompt: { kind: "ask", questions: [{ id: "next", question: sized(int(200, 600)), options: [{ label: "Continue" }, { label: "Stop" }] }] } }
          : { kind: "marker", text: `<system-notice>\n${sized(int(5000, 10000))}\n</system-notice>` })
        : { kind: "compaction", summary: sized(int(1400, 1900)), tokens_before: int(150000, 190000) };
      items.push(item(index, index, body, Math.min(170, n)));
    }
    return items;
  }

  const allItems = [];
  const integrator = fixture.shape === "integrator" || query.get("shape") === "integrator";
  const integratorTurns = num("turns", 154), integratorItems = num("items", 2848), lastTurnItems = num("lastTurn", 862);
  const totalPairs = integrator ? integratorTurns : fixture.older + fixture.replies;
  if (integrator) {
    const earlier = Math.max(0, integratorItems - lastTurnItems);
    // Two long earlier turns, at about 60% and 85% of the thread.
    const long = new Map([[Math.round(integratorTurns * 0.6), Math.min(500, Math.floor(earlier / 4))], [Math.round(integratorTurns * 0.85), Math.min(500, Math.floor(earlier / 4))]]);
    let small = earlier - [...long.values()].reduce((sum, size) => sum + size, 0);
    for (let i = 1; i < integratorTurns; i++) {
      if (long.has(i)) { allItems.push(...integratorTurn(i, long.get(i), { prose: 0.06, quiet: i === Math.round(integratorTurns * 0.6) ? 160 : 0 })); continue; }
      const remaining = integratorTurns - i - [...long.keys()].filter(turn => turn > i).length;
      const size = remaining <= 1 ? Math.max(2, small) : Math.max(2, Math.min(small - 2 * (remaining - 1), Math.round(small / remaining * (0.3 + 1.4 * R()))));
      small -= size;
      allItems.push(...integratorTurn(i, size));
    }
    allItems.push(...integratorTurn(integratorTurns, Math.max(1, integratorItems - allItems.length), { last: true, prose: 0.075, quiet: 200 }));
    allItems.splice(Math.floor(allItems.length / 3), 0, item(integratorTurns, integratorTurns, { kind: "attachment", attachment_id: "att-integrator", name: "trace.zip", size: 1_048_576, caption: null }, 1));
    allItems.splice(Math.floor(allItems.length / 2), 0, item(integratorTurns, integratorTurns, { kind: "turn_ended", end: "completed", retryable: false }, 2, false));
    allItems.length = Math.min(allItems.length, integratorItems);
  } else for (let i = 1; i <= totalPairs; i++) allItems.push(...replyPair(i));
  // First item of the snapshot window: everything before it is older history.
  let baseStart = integrator ? 0 : allItems.findIndex((it) => it.turn_id === `turn-${fixture.older + 1}`);
  if (baseStart < 0) baseStart = allItems.length;
  // Like the server, the snapshot holds at most the newest `snapshotCap` items.
  const boundary = () => fixture.snapshotCap > 0 ? Math.max(baseStart, allItems.length - fixture.snapshotCap) : baseStart;
  let snapshotStart = boundary();
  const cursorFor = (start) => (start > 0 ? `cursor:${start}` : null);

  // ---------------------------------------------------------------------------
  // Server objects (generated client-api types)
  // ---------------------------------------------------------------------------
  const settingsObj = {
    auto_settle_on_close: true, auto_settle_on_merge: true, refresh_interval_secs: 60, revision: 3,
    secret_store: { kind: "keychain", location: "macOS Keychain (service codes.noli)" },
    omp: { default_profile: "default", model_thinking: {}, profiles: [{ id: "default", name: "Default", enabled: true, source: { kind: "managed" } }] },
    default_workspace: "worktree", remote_branch_preferences: {}, task_dismissal: null,
  };
  const descriptor = { arch: "aarch64", auth: { methods: ["peer_credentials"] }, hostname: "perf-mac", label: "Perf Mac", os: "macos", server_id: "srv-perf", server_version: "0.0.0-perf", wire_versions: [1] };
  const machines = [{
    machine: { id: MACHINE, label: "This Mac", hostname: "perf-mac", transport: { kind: "local" } },
    state: { state: "connected", server: descriptor, session: { method: "peer_credentials", scopes: ["read", "operate", "admin"], session_id: "sess-perf" } },
  }];
  const serverInfo = {
    agent_protocol_version: 1,
    agents: [{ id: "omp", name: "Oh My Pi", state: "available", detail: "", version: "1.0.0" }],
    arch: "aarch64", checked_ms: T0, database: { head: 1000, schema_version: 1 }, forges: fixture.forges ?? [], git_version: "2.50.0",
    home: "/Users/perf", hostname: "perf-mac",
    model_catalogs: { default: { models: [
      { id: "anthropic/claude-sonnet-4", name: "Claude Sonnet 4", provider: "anthropic", reasoning: true, thinking_levels: ["low", "medium", "high"], context_window: 200000 },
      { id: "openai/gpt-5", name: "GPT-5", provider: "openai", reasoning: true, thinking_levels: ["low", "medium", "high"], context_window: 400000 },
    ], refreshing: false, roles: [{ name: "default", model: "anthropic/claude-sonnet-4", selector: "anthropic/claude-sonnet-4" }], default_effort: "medium", fetched_ms: T0 } },
    omp_setup: {}, os: "macos", server_id: "srv-perf", server_version: "0.0.0-perf", started_ms: T0, terminal_editors: [], ui_api_version: 1, wire_version: 1,
    forge_approval_inputs: fixture.forgeApprovalInputs ?? [], forge_approval_revision: 1,
  };
  const project = { id: PROJECT, name: "noli", path: "/Users/perf/src/noli", is_git: true, default_branch: "main", repository: { key: "fixture/noli" }, revision: 5 };
  function summary(id, title, extra = {}) {
    return {
      id, title, project_id: PROJECT, binding_id: BINDING, activity: "idle", changes: [], created_ms: T0, last_activity_ms: T0 + totalPairs * 180_000,
      needs_attention: false, revision: 20, preview: "Reply ready.",
      settings: { approval: "agent_default", model: "anthropic/claude-sonnet-4", thinking: "medium", profile: "default" },
      settlement: { auto_settle_disabled: false, kept_active: false, settled: false }, state: "active", unread: false,
      workspace: { kind: "worktree", path: `/Users/perf/src/noli/.worktrees/${id}`, branch: `perf/${id}`, base: "main" },
      git: { ahead: 2, ahead_of_default: 2, behind: 0, branch: `perf/${id}`, dirty: false, upstream: null, fetched_ms: T0 },
      ...extra,
    };
  }
  const threads = {
    [THREAD]: summary(THREAD, "Perf: long conversation"),
    "thread-short-1": summary("thread-short-1", "Fix flaky stream test", { last_activity_ms: T0 + 1000 }),
    "thread-short-2": summary("thread-short-2", "Package server for Linux", { last_activity_ms: T0 + 500 }),
  };
  const backgroundCount = Number(query.get("backgroundThreads") ?? 24);
  for (let i = 0; i < backgroundCount; i++) threads[`thread-bg-${i}`] = summary(`thread-bg-${i}`, `Background A${i}`, { last_activity_ms: T0 + i * 100 });
  const remoteThreads = Object.fromEntries(Array.from({ length: backgroundCount }, (_, i) => {
    const id = `thread-remote-${i}`;
    return [id, summary(id, `Remote background A${i}`, { last_activity_ms: T0 + i * 100 })];
  }));
  const REMOTE = "remote-perf";
  machines.push({ machine: { id: REMOTE, label: "Remote Linux", hostname: "perf-remote", transport: { kind: "mesh", instance_id: "fixture-remote" } }, state: { state: "connected", server: { ...descriptor, hostname: "perf-remote", os: "linux", server_id: "srv-remote" }, session: { method: "peer_credentials", scopes: ["read", "operate", "admin"], session_id: "sess-remote" } } });
  const shortItems = Object.fromEntries(["thread-short-1", "thread-short-2"].map((id) => {
    const items = [];
    for (let i = 1; i <= 4; i++) items.push(...replyPair(i));
    return [id, items];
  }));
  for (const [id, extra] of Object.entries(fixture.threads ?? {})) {
    threads[id] = summary(id, extra.title, { last_activity_ms: T0 + totalPairs * 180_000 + 1, ...(extra.activity ? { activity: extra.activity } : {}), ...(extra.approval ? { settings: { approval: extra.approval, model: "anthropic/claude-sonnet-4", thinking: "medium", profile: "default" } } : {}) });
    shortItems[id] = extra.items;
  }
  const messageQueue = { revision: 0, items: [], held: null };
  const nativeQueue = { steering: [], follow_up: [] };
  let fixtureSessionActivity = "idle";
  const liveState = () => ({
    capabilities: ["interrupt", "steer", "follow_up", "branch", "model_switch", "thinking_levels", "compact", "slash_commands", "answer_input"],
    process: "live", queue: { steering: [...nativeQueue.steering], follow_up: [...nativeQueue.follow_up] }, running_tools: [], statuses: [], subagents: [], widgets: [],
    session: { activity: fixtureSessionActivity, model: { id: "anthropic/claude-sonnet-4", name: "Claude Sonnet 4" }, thinking: "medium", context: { percent: 22, tokens: 44000, window: 200000 } },
  });
  function snapshotFor(threadId) {
    if (threadId === THREAD) {
      // Like the server, mark the prompts before the window (`turns`).
      const turns = allItems.slice(0, snapshotStart).filter((it) => it.body.kind === "prompt").map((it) => ({ item_id: it.id, preview: [...it.body.text].slice(0, 240).join("") }));
      return { thread: threads[THREAD], items: allItems.slice(snapshotStart), before: cursorFor(snapshotStart), live: liveState(), queued: messageQueue, position: 1000, turns };
    }
    return { thread: threads[threadId], items: shortItems[threadId] ?? [], before: null, live: liveState(), queued: { revision: 0, items: [], held: null }, position: 1000 };
  }
  // In Tauri, Rust serializes the batch off the renderer. Pre-encode immutable
  // fixture history during setup, not inside the measured click task. Keep
  // client_next's JSON.parse: receiving/decoding the batch is real UI work.
  const historyJson = Object.fromEntries([THREAD, ...Object.keys(shortItems)].map(id => [id, JSON.stringify(snapshotFor(id).items)]));
  /** Re-encodes the long thread's snapshot after its history grew. */
  function refreshHistory() {
    snapshotStart = boundary();
    historyJson[THREAD] = JSON.stringify(snapshotFor(THREAD).items);
  }
  const remote = fixture.repository && { forge: fixture.repository.forge, host: fixture.repository.host, path: fixture.repository.path, key: `${fixture.repository.host}/${fixture.repository.path}`.toLowerCase(), remote: "origin", web_url: `https://${fixture.repository.host}/${fixture.repository.path}` };
  const gitState = (threadId) => ({ ahead: 2, behind: 0, branch: `perf/${threadId}`, checked_ms: Date.now(), default_branch: "main", dirty: false, has_commits: true, is_git: true,
    remotes: remote ? [{ name: "origin", fetch_url: `${remote.web_url}.git`, push_url: `${remote.web_url}.git`, web_url: remote.web_url, identity: remote }] : [], target: remote || null });

  // ---------------------------------------------------------------------------
  // Tauri internals
  // ---------------------------------------------------------------------------
  const callbacks = new Map();
  let callbackSeq = 1;
  const listeners = new Map(); // event name -> Map(eventId -> callbackId)
  let listenerSeq = 1;
  const streams = new Map(); // stream id -> { machineId, request }
  let streamSeq = 1;
  const unhandled = [];
  const clone = (v) => JSON.parse(JSON.stringify(v));

  function uiError(code, message, cls = "unavailable") {
    return { class: cls, code, message, correlation_id: "perf", retry: { kind: "never" } };
  }

  /** Delivers a Tauri event; payload is JSON text, parsed per delivery like real IPC. */
  function emitEvent(name, payloadJson) {
    const map = listeners.get(name);
    if (!map) return 0;
    let n = 0;
    for (const [eventId, cbId] of map) {
      const cb = callbacks.get(cbId);
      if (cb) { cb({ event: name, id: eventId, payload: JSON.parse(payloadJson) }); n++; }
    }
    return n;
  }
  // Stream delivery. Builds before acknowledged pull delivery (#35) listen to
  // `noli://stream` pushes; current builds call `client_attach` and then pull
  // batches with `client_next(applied)`, as the native shell's outbox does
  // (crates/noli-client/src/delivery.rs: one unacknowledged batch, at most
  // BATCH_BYTES per batch unless one envelope is larger). This outbox does not
  // fold deltas or apply backpressure, so its queue bytes and ages are an upper
  // bound on what the native outbox would hold for the same producer.
  const BATCH_BYTES = 1 << 20;
  const outbox = { attached: false, pending: [], pendingBytes: 0, inFlight: null, acked: 0, waiter: null };
  const deliveryStats = () => ({ maxPendingBytes: 0, maxUnackedBytes: 0, maxEventAgeMs: 0, maxApplyMs: 0, batches: 0, envelopes: 0 });
  let delivery = deliveryStats();
  function emitEnvelope(envelope) {
    const json = typeof envelope === "string" ? envelope : JSON.stringify(envelope);
    if (!outbox.attached) return emitEvent("noli://stream", json);
    outbox.pending.push({ json, bytes: json.length, at: performance.now() });
    outbox.pendingBytes += json.length;
    delivery.maxPendingBytes = Math.max(delivery.maxPendingBytes, outbox.pendingBytes + (outbox.inFlight?.bytes ?? 0));
    const waiter = outbox.waiter;
    outbox.waiter = null;
    waiter?.();
    return 1;
  }
  async function nextBatch(applied) {
    for (;;) {
      const out = outbox.inFlight;
      if (out) {
        if (out.seq > applied) return out.text;
        // Applied and presented: the next pull is the acknowledgement.
        delivery.maxApplyMs = Math.max(delivery.maxApplyMs, performance.now() - out.sent);
        outbox.acked = out.seq;
        outbox.inFlight = null;
      }
      if (outbox.pending.length) {
        const taken = [];
        let bytes = 0;
        while (outbox.pending.length && (!taken.length || bytes + outbox.pending[0].bytes <= BATCH_BYTES)) {
          const next = outbox.pending.shift();
          bytes += next.bytes;
          taken.push(next);
        }
        outbox.pendingBytes -= bytes;
        const sent = performance.now();
        delivery.maxEventAgeMs = Math.max(delivery.maxEventAgeMs, sent - taken[0].at);
        delivery.maxUnackedBytes = Math.max(delivery.maxUnackedBytes, bytes);
        delivery.batches++;
        delivery.envelopes += taken.length;
        const seq = outbox.acked + 1;
        outbox.inFlight = { seq, bytes, sent, text: `{"seq":${seq},"envelopes":[${taken.map((p) => p.json).join(",")}]}` };
        return outbox.inFlight.text;
      }
      const { promise, resolve } = Promise.withResolvers();
      outbox.waiter = resolve;
      await promise;
    }
  }
  function emitItems(streamId, items) {
    emitEnvelope({ machine_id: streams.get(streamId)?.machineId ?? MACHINE, stream_id: streamId, event: { kind: "items", items } });
  }

  const preferenceSnapshots = new Map();
  function preferenceSnapshot(machineId) {
    if (!preferenceSnapshots.has(machineId)) preferenceSnapshots.set(machineId, { revision: "1", entries: [], sync: { group_id: fixture.preferenceGroup ?? null, peers: [], conflicts: [], pending_profiles: [], pending_keys: [], application_errors: {} }, pending: false });
    return preferenceSnapshots.get(machineId);
  }
  function publishPreferences(machineId) {
    for (const [id, stream] of streams) if (stream.machineId === machineId && stream.request.stream === "preferences") emitItems(id, [{ stream: "preferences", item: preferenceSnapshot(machineId) }]);
  }

  function openStream(machineId, request) {
    const id = streamSeq++;
    streams.set(id, { machineId, request });
    // Like the shell, events arrive as separate tasks after `client_open` replies.
    setTimeout(() => {
      if (!streams.has(id)) return;
      switch (request.stream) {
        case "shell":
          emitItems(id, [
            { stream: "shell", item: { type: "snapshot", position: 1000, reason: "initial", projects: (machineId === REMOTE ? fixture.remoteProjects : undefined) ?? fixture.projects ?? [project], threads: fixture.empty ? [] : Object.values(machineId === REMOTE ? remoteThreads : threads) } },
            { stream: "shell", item: { type: "synced", position: 1000 } },
          ]);
          break;
        case "server": emitItems(id, [{ stream: "server", item: machineId === REMOTE ? { ...serverInfo, server_id: "srv-remote", hostname: "perf-remote", os: "linux", model_catalogs: fixture.remoteCatalogs ?? serverInfo.model_catalogs } : serverInfo }]); break;
        case "settings": emitItems(id, [{ stream: "settings", item: settingsObj }]); break;
        case "preferences": emitItems(id, [{ stream: "preferences", item: preferenceSnapshot(machineId) }]); break;
        case "workspace": emitItems(id, [{ stream: "workspace", item: { changes: [], checked_ms: Date.now(), thread_id: request.thread_id } }]); break;
        case "terminal": emitItems(id, [{ stream: "terminal", item: { type: "reset", data: "Synthetic terminal fixture\r\n$ ", offset: 0 } }]); break;
        case "thread":
          {
            if (request.thread_id === THREAD) window.__noliPerf.agent.persist();
            const snapshot = snapshotFor(request.thread_id);
            const items = request.thread_id === THREAD && queueCalls.length ? JSON.stringify(snapshot.items) : historyJson[request.thread_id] ?? "[]";
            const body = `{"thread":${JSON.stringify(snapshot.thread)},"items":${items},"before":${JSON.stringify(snapshot.before)},"live":${JSON.stringify(snapshot.live)},"queued":${JSON.stringify(snapshot.queued)},"position":1000${snapshot.turns?.length ? `,"turns":${JSON.stringify(snapshot.turns)}` : ""}}`;
            emitEnvelope(`{"machine_id":${JSON.stringify(machineId)},"stream_id":${id},"event":{"kind":"items","items":[{"stream":"thread","item":{"type":"snapshot","reason":"initial","snapshot":${body}}},{"stream":"thread","item":{"type":"synced","position":1000}}]}}`);
          }
          break;
        case "access": emitItems(id, [{ stream: "access", item: [] }]); break;
      }
    }, 0);
    return id;
  }

  // Admission, native transfer and history are independent qualification phases.
  const queueCalls = [];
  const heldQueueCommands = new Set();
  const gatedQueueCommands = new Map();
  const fixtureTurns = new Map();
  let queuePosition = 3000;
  function publishQueue() {
    window.__noliPerf.emitThread([{ type: "queued", position: ++queuePosition, queue: clone(messageQueue) }]);
  }
  function publishPrompt(turn) {
    const prompt = { id: `turn:${turn.id}`, turn_id: turn.id, binding_id: BINDING, on_path: true, entry_id: turn.history ? `entry:${turn.id}` : null, created_ms: turn.created, body: { kind: "prompt", text: turn.text, images: turn.images, delivery: turn.delivery, state: turn.state } };
    const history = turn.threadId === THREAD ? allItems : (shortItems[turn.threadId] ??= []);
    const index = history.findIndex(item => item.id === prompt.id);
    if (index < 0) history.push(prompt); else history[index] = prompt;
    if (turn.threadId !== THREAD) historyJson[turn.threadId] = JSON.stringify(history);
    window.__noliPerf.emitThread([{ type: "timeline", position: ++queuePosition, item: prompt }], turn.threadId);
  }
  function admitTurn(id, content) {
    if (!id) throw uiError("turn.id_required", "The caller must provide a turn ID.", "invalid_input");
    if (fixtureTurns.has(id)) return fixtureTurns.get(id);
    const turn = { id, threadId: content.thread_id ?? THREAD, text: content.text, images: content.images ?? [], delivery: content.delivery ?? "prompt", state: "pending", created: Date.now(), history: false };
    fixtureTurns.set(id, turn);
    publishPrompt(turn);
    return turn;
  }
  function queueFixtureCall(cmd, execute) {
    queueCalls.push(clone(cmd));
    if (queueCalls.length > 1000) queueCalls.shift();
    if (!heldQueueCommands.has(cmd.command)) return execute();
    return new Promise((resolve, reject) => {
      const pending = gatedQueueCommands.get(cmd.command) ?? [];
      pending.push({ execute, resolve, reject });
      gatedQueueCommands.set(cmd.command, pending);
    });
  }
  function mutateQueue(cmd) {
    if (cmd.thread_id !== THREAD) throw uiError("thread.unknown", "Unknown queue fixture thread.", "invalid_input");
    if (cmd.command === "queued.add") {
      if (!cmd.id) throw uiError("queued.id_required", "The caller must provide a queued message ID.", "invalid_input");
      if (!messageQueue.items.some(item => item.id === cmd.id)) {
        const now = Date.now();
        messageQueue.items.push({ id: cmd.id, text: cmd.text, context_source: cmd.context_source ?? null, images: cmd.images ?? [], created_ms: now, updated_ms: now });
        messageQueue.revision++;
        publishQueue();
      }
      return { id: cmd.id, revision: messageQueue.revision };
    }
    if (cmd.command === "queued.resume") {
      if (messageQueue.held !== null) { messageQueue.held = null; messageQueue.revision++; publishQueue(); }
      return;
    }
    if (cmd.expected_revision !== messageQueue.revision) throw uiError("queued.conflict", "The queue changed. Refresh and retry.", "conflict");
    const index = messageQueue.items.findIndex(item => item.id === cmd.id);
    if (index < 0) throw uiError("queued.gone", "The queued message is no longer available.", "conflict");
    const message = messageQueue.items[index];
    if (cmd.command === "queued.edit") {
      if (message.text === cmd.text && message.context_source === (cmd.context_source ?? null) && JSON.stringify(message.images) === JSON.stringify(cmd.images ?? [])) return;
      Object.assign(message, { text: cmd.text, context_source: cmd.context_source ?? null, images: cmd.images ?? [], updated_ms: Date.now() });
    } else if (cmd.command === "queued.move") {
      if (cmd.before_id === cmd.id) return;
      if (cmd.before_id != null && !messageQueue.items.some(item => item.id === cmd.before_id)) throw uiError("queued.gone", "The reorder target is no longer available.", "conflict");
      messageQueue.items.splice(index, 1);
      const before = cmd.before_id == null ? messageQueue.items.length : messageQueue.items.findIndex(item => item.id === cmd.before_id);
      if (before === index) { messageQueue.items.splice(index, 0, message); return; }
      messageQueue.items.splice(before, 0, message);
    } else {
      if (cmd.command === "queued.steer") admitTurn(cmd.turn_id, { ...message, delivery: "steer" });
      messageQueue.items.splice(index, 1);
      if (!messageQueue.items.length) messageQueue.held = null;
    }
    messageQueue.revision++;
    publishQueue();
  }

  let queueWatch = null;
  const probeNodes = new WeakMap();
  let probeNodeSequence = 0;
  function sampleQueueFrame(watch) {
    if (queueWatch !== watch) return;
    const rows = [...document.querySelectorAll(watch.kind === "timeline" ? ".thread .row.user" : ".thread [data-queued-id]")].filter(row => (row.querySelector(watch.kind === "timeline" ? ".bubble-text" : ".q-text")?.textContent ?? "").includes(watch.text));
    const node = rows[0];
    const row = node?.closest("[data-row-id], [data-queued-id]") ?? node;
    if (node && !probeNodes.has(node)) probeNodes.set(node, ++probeNodeSequence);
    if (watch.frames.length < 2000) watch.frames.push({ at: performance.now(), phase: watch.phase, count: rows.length, node: node ? probeNodes.get(node) : null, rowId: row?.getAttribute("data-row-id") ?? row?.getAttribute("data-queued-id") ?? null, cancel: !!node?.querySelector('[aria-label="Cancel pending message"]') });
    requestAnimationFrame(() => sampleQueueFrame(watch));
  }
  const queueProbe = {
    hold(command) { heldQueueCommands.add(command); },
    release(command) {
      heldQueueCommands.delete(command);
      const pending = gatedQueueCommands.get(command) ?? [];
      gatedQueueCommands.delete(command);
      for (const request of pending) {
        try { request.resolve(request.execute()); } catch (error) { request.reject(error); }
      }
      return pending.length;
    },
    snapshot() { return clone({ queue: messageQueue, native: nativeQueue, calls: queueCalls, turns: [...fixtureTurns.values()], gated: [...gatedQueueCommands].map(([command, pending]) => ({ command, count: pending.length })) }); },
    request(command) { return clientCall({ command }); },
    begin(text, kind = "timeline") {
      if (queueWatch) throw new Error("Finish the current queue frame probe first.");
      const watch = queueWatch = { text, kind, phase: "click", frames: [] };
      requestAnimationFrame(() => sampleQueueFrame(watch));
    },
    phase(phase) { if (!queueWatch) throw new Error("No active queue frame probe."); queueWatch.phase = phase; },
    finish() { const result = clone(queueWatch); queueWatch = null; return result; },
    holdQueue(reason = "restarted") { messageQueue.held = reason; messageQueue.revision++; publishQueue(); },
    advance(turnId, phase) {
      const turn = fixtureTurns.get(turnId);
      if (!turn) throw new Error(`Unknown fixture turn ${turnId}`);
      if (turn.state === "cancelled") throw new Error("A cancelled turn cannot reach the native adapter.");
      if (phase === "delivering") { turn.state = "delivering"; publishPrompt(turn); }
      else if (phase === "native") {
        turn.state = "sent";
        if (turn.delivery !== "prompt") nativeQueue[turn.delivery === "steer" ? "steering" : "follow_up"].push(turn.text);
        publishPrompt(turn);
        window.__noliPerf.live({ event: "queue", queue: clone(nativeQueue) });
      } else if (phase === "cleared") {
        nativeQueue.steering.length = 0; nativeQueue.follow_up.length = 0;
        window.__noliPerf.live({ event: "queue", queue: clone(nativeQueue) });
      } else if (phase === "history") { turn.state = "sent"; turn.history = true; publishPrompt(turn); }
      else throw new Error(`Unknown queue lifecycle phase ${phase}`);
    },
  };

  const NO_RESULT = new Set(["terminal.resize", "terminal.close", "omp.install", "omp.update_check", "omp.update", "bridge.update_check", "bridge.update", "access.revoke", "projects.cancel_clone", "threads.delete", "turns.interrupt", "inputs.answer", "session.set_model", "session.set_thinking", "session.set_approval", "session.compact", "session.handoff", "session.stop", "workspace.commit"]);

  function clientCall(call, machineId = MACHINE) {
    const cmd = call.command;
    const name = cmd.command;
    const ok = (result) => (result === undefined ? { command: name } : { command: name, result });
    switch (name) {
      case "gateway": {
        // Navigation qualification opens Usage against an empty Gateway ledger.
        const op = cmd.request.op;
        if (op === "usage.series" || op === "usage.breakdown") return ok({ op, result: [] });
        if (op === "usage.overview") {
          const token = { value: 0, quality: "reported", completeness: "complete" };
          const money = { usd: 0, quality: "reported", completeness: "complete" };
          return ok({ op, result: {
            totals: { interval: null, requests: 0, attempts: 0, failures: 0, input: token, output: token, cache_read: token, cache_write: token, reasoning: token, api_charges_usd: money, subscription_value_usd: money, ttft_p50_ms: null, latency_p50_ms: null },
            plan_savings: { accounts: 0, api_equivalent_usd: money, configured_plan_cost_usd: null, value_ratio: null, missing_price_accounts: [], uses_fleet_prices: cmd.request.query.machines.scope === "fleet", account_selection_complete: true },
            quota: [], freshness: [],
          } });
        }
        break;
      }
      case "projects.branches": return ok({ current: "refs/heads/main", branches: [
        { name: "main", reference: "refs/heads/main", remote: false, committed_ms: T0 },
        { name: "origin/main", reference: "refs/remotes/origin/main", remote: true, committed_ms: T0 },
        { name: "topic", reference: "refs/heads/topic", remote: false, committed_ms: T0 },
      ] });
      case "threads.create": return queueFixtureCall(cmd, () => {
        const id = `thread-created-${queueCalls.filter(call => call.command === "threads.create").length}`;
        const created = summary(id, "New thread", { project_id: cmd.project_id, settings: cmd.settings, state: "draft", workspace: { kind: cmd.project_id ? (cmd.worktree ? "worktree" : "checkout") : "temporary", path: "/tmp/fixture-new-thread", base: cmd.base, branch: cmd.worktree ? "noli/new-thread" : "main" } });
        threads[id] = created;
        if (machineId === REMOTE) remoteThreads[id] = created;
        for (const [streamId, stream] of streams) if (stream.machineId === machineId && stream.request.stream === "shell") emitItems(streamId, [{ stream: "shell", item: { type: "thread", thread: created, position: ++queuePosition } }]);
        return ok(created);
      });
      case "preferences.get": return ok(clone(preferenceSnapshot(machineId)));
      case "preferences.apply": return queueFixtureCall(cmd, () => {
        const snapshot = preferenceSnapshot(machineId);
        for (const { key, change } of cmd.request.edits) {
          let entry = snapshot.entries.find(entry => JSON.stringify(entry.key) === JSON.stringify(key));
          if (!entry) {
            const default_value = { field: key.field, value: null };
            entry = { key, default_value, effective: default_value, source: "default", local: null, fleet: null, candidates: [], conflict: false };
            snapshot.entries.push(entry);
          }
          entry[cmd.request.scope === "fleet" ? "fleet" : "local"] = change.mode === "inherit" ? null : change;
          const desired = entry.local ?? entry.fleet;
          entry.effective = desired?.mode === "set" ? desired.value : entry.default_value;
          entry.source = entry.local ? "this_machine" : entry.fleet ? "fleet" : "default";
        }
        snapshot.revision = String(Number(snapshot.revision) + 1);
        publishPreferences(machineId);
        return ok(clone(snapshot));
      });
      case "threads.history":
      case "threads.binding_history": {
        if (cmd.thread_id !== THREAD) return ok({ items: [], before: null });
        const end = cmd.before ? Number(String(cmd.before).split(":")[1]) : allItems.length;
        const start = Math.max(0, end - (cmd.limit ?? fixture.pageSize));
        return ok({ items: allItems.slice(start, end), before: cursorFor(start) });
      }
      case "threads.mark_read": return ok(threads[cmd.thread_id]);
      case "threads.bindings": return ok({ binding_id: BINDING, bindings: [{ binding_id: BINDING, created_ms: T0, state: "active" }], entries: [] });
      case "workspace.git": case "workspace.refresh_git": {
        const result = ok(gitState(cmd.thread_id));
        if (!fixture.gitDelay) return result;
        const { promise, resolve } = Promise.withResolvers();
        setTimeout(resolve, fixture.gitDelay, result);
        return promise;
      }
      case "terminal.open": return ok({ terminal_id: `fixture-terminal-${cmd.thread_id}` });
      case "session.commands": return ok(fixture.commands ?? []);
      case "agents.list":
        childStats.rosterReads++; children.startRoster();
        return ok({ agents: childCount && cmd.thread_id !== THREAD ? [] : fixture.agents, capabilities: {}, definitions: [], discovery: { detail: "", pending: [], restored: [], status: "none" } });
      case "agents.output": {
        const page = childOutput(cmd.agent_id, cmd.offset);
        const bytes = new TextEncoder().encode(JSON.stringify(page)).byteLength;
        childStats.outputCalls++; childStats.outputBytes += bytes;
        const row = childReads.get(cmd.agent_id) ?? { calls: 0, bytes: 0 };
        row.calls++; row.bytes += bytes; childReads.set(cmd.agent_id, row);
        return ok(page);
      }
      case "settings.get": case "settings.patch": return ok(settingsObj);
      case "server.info": case "server.rescan": return ok(serverInfo);
      case "projects.icon": return ok(null);
      case "queued.add": case "queued.edit": case "queued.move": case "queued.remove": case "queued.steer": case "queued.resume":
        return queueFixtureCall(cmd, () => ok(mutateQueue(cmd)));
      case "turns.send":
        return queueFixtureCall(cmd, () => { admitTurn(cmd.turn_id, cmd); return ok({ turn_id: cmd.turn_id }); });
      case "turns.cancel":
        return queueFixtureCall(cmd, () => {
          const turn = fixtureTurns.get(cmd.turn_id);
          if (!turn) return ok({ status: "unknown" });
          if (turn.state !== "pending" && turn.state !== "cancelled") return ok({ status: "delivered" });
          turn.state = "cancelled"; publishPrompt(turn);
          return ok({ status: "cancelled" });
        });
      case "omp.control":
        if (cmd.request?.action === "workflow") return ok({ kind: "workflow", data: { completion: true } });
        if (cmd.request?.action === "settings") return ok({ kind: "settings", data: { profile: cmd.profile, revision: "fixture-1", runtime_version: "18.11.3", settings: [{ key: "tools.approvalMode", value: "write", value_type: "enum", choices: ["always-ask", "write", "yolo"], portable: true, status: "applied" }], sync: { group_id: null, peers: [], conflicts: [], pending_profiles: [], pending_keys: [], application_errors: {} } } });
        break;
    }
    if (NO_RESULT.has(name)) return ok();
    unhandled.push(`client_call:${name}`);
    throw uiError("perf.unsupported", `Synthetic IPC does not implement ${name}`);
  }

  function handle(cmd, args) {
    switch (cmd) {
      case "plugin:event|listen": {
        const eventId = listenerSeq++;
        if (!listeners.has(args.event)) listeners.set(args.event, new Map());
        listeners.get(args.event).set(eventId, args.handler);
        return eventId;
      }
      case "plugin:event|unlisten":
        listeners.get(args.event)?.delete(args.eventId);
        return null;
      case "plugin:event|emit": case "plugin:event|emit_to":
        emitEvent(args.event, JSON.stringify(args.payload ?? null));
        return null;
      case "client_machines": return machines;
      case "dictation_status": return { enabled: false, state: "disabled", models: [], download: null };
      case "mesh_status": return { controllers: [], enabled: false, instance_id: "perf", name: "perf-mac", pairings: [], peers: [], servers: [], state: "disabled" };
      case "client_open": return openStream(args.machineId, args.stream);
      case "client_close": streams.delete(args.streamId); return null;
      case "client_call": return clientCall(args.call, args.machineId);
      case "machine_reconnect": case "links_open": case "editors_open": return null;
      case "machine_update": return machines[0];
      case "editors_list": return [];
      case "drafts_shutdown_ready": case "drafts_shutdown_complete": return null;
      case "text_file_save":
        (fixture.savedTextFiles ??= []).push({ kind: args.kind, text: args.text });
        if (fixture.textSaveResult === "failed") throw uiError("export.save_failed", "Synthetic export failure", "storage");
        return fixture.textSaveResult !== "cancelled";
    }
    unhandled.push(cmd);
    throw uiError("perf.unsupported", `Synthetic IPC does not implement ${cmd}`);
  }

  window.__TAURI_INTERNALS__ = Object.assign(window.__TAURI_INTERNALS__ || {}, {
    metadata: { currentWindow: { label: "main" }, currentWebview: { windowLabel: "main", label: "main" } },
    plugins: { path: { sep: "/", delimiter: ":" } },
    convertFileSrc: (path, protocol = "asset") => `${protocol}://localhost/${encodeURIComponent(path)}`,
    transformCallback(callback, once = false) {
      const id = callbackSeq++;
      callbacks.set(id, (data) => { if (once) callbacks.delete(id); return callback && callback(data); });
      return id;
    },
    unregisterCallback(id) { callbacks.delete(id); },
    runCallback(id, data) { callbacks.get(id)?.(data); },
    callbacks,
    async invoke(cmd, args = {}) {
      // The pulled batch is already serialized text, parsed once like real IPC.
      if (cmd === "client_next") return JSON.parse(await nextBatch(args.applied));
      if (cmd === "client_attach") { outbox.attached = true; return null; }
      // Results cross a serialization boundary in the real shell too.
      return clone((await handle(cmd, args)) ?? null);
    },
  });
  window.__TAURI_EVENT_PLUGIN_INTERNALS__ = Object.assign(window.__TAURI_EVENT_PLUGIN_INTERNALS__ || {}, {
    unregisterListener(event, eventId) { listeners.get(event)?.delete(eventId); },
  });

  // ---------------------------------------------------------------------------
  // Instrumentation
  // ---------------------------------------------------------------------------
  const longTasks = [];
  const events = [];
  const frames = [];
  let mdInstalls = 0;
  // Installs into a live streaming draft (`.draft .md`) are expected per
  // presented batch. Installs into a non-draft `.md` element that was already
  // shown at the last reset re-rendered existing history ("historical").
  let draftInstalls = 0, historicalInstalls = 0;
  let shownAtReset = new WeakSet();
  let mutations = 0;
  let lastMutation = 0;
  try {
    new PerformanceObserver((list) => { for (const e of list.getEntries()) longTasks.push({ start: e.startTime, duration: e.duration }); })
      .observe({ type: "longtask", buffered: true });
  } catch {}
  try {
    new PerformanceObserver((list) => {
      for (const e of list.getEntries()) events.push({ name: e.name, start: e.startTime, duration: e.duration, delay: e.processingStart - e.startTime, processing: e.processingEnd - e.processingStart });
    }).observe({ type: "event", durationThreshold: 16, buffered: true });
  } catch {}
  const frame = (t) => { frames.push(t); requestAnimationFrame(frame); };
  requestAnimationFrame(frame);

  function startMutationObserver() {
    new MutationObserver((records) => {
      lastMutation = performance.now();
      mutations += records.length;
      if (!fixture.md) return;
      for (const r of records) {
        // Markdown.svelte installs rendered HTML with `root.innerHTML = html` on `.md`.
        if (r.type === "childList" && r.addedNodes.length && r.target.nodeType === 1 && r.target.classList.contains("md")) {
          mdInstalls++;
          if (r.target.closest(".draft")) draftInstalls++;
          else if (shownAtReset.has(r.target)) historicalInstalls++;
        }
      }
    }).observe(document.documentElement, { childList: true, subtree: true, characterData: true });
  }
  if (document.documentElement) startMutationObserver();
  else document.addEventListener("readystatechange", startMutationObserver, { once: true });

  const pct = (sorted, p) => (sorted.length ? sorted[Math.min(sorted.length - 1, Math.floor(p * (sorted.length - 1) + 0.5))] : 0);
  const round = (v) => Math.round(v * 10) / 10;
  let resetAt = performance.now();
  let mdAtReset = 0, draftAtReset = 0, historicalAtReset = 0;
  let mutationsAtReset = 0;

  function threadStreamId(threadId = THREAD) {
    let found = null;
    for (const [id, s] of streams) if (s.request.stream === "thread" && s.request.thread_id === threadId) found = id;
    return found;
  }
  let liveSeq = 0;

  window.__noliPerf = {
    fixture,
    counts: { snapshotItems: allItems.length - snapshotStart, olderItems: snapshotStart, totalItems: allItems.length },
    queueProbe,
    children,
    unhandled,
    THREAD, MACHINE,
    backend: { streams, listeners, threads, remoteThreads, REMOTE, emitItems, preferenceSnapshot, publishPreferences },
    reset() {
      resetAt = performance.now();
      longTasks.length = 0; events.length = 0;
      mdAtReset = mdInstalls; draftAtReset = draftInstalls; historicalAtReset = historicalInstalls; mutationsAtReset = mutations;
      shownAtReset = new WeakSet(document.querySelectorAll(".md"));
      delivery = deliveryStats();
      return resetAt;
    },
    now: () => performance.now(),
    lastMutation: () => lastMutation,
    /** Resolves once no DOM mutation happened for `quietMs`; returns the last mutation time and first frame after it. */
    waitQuiet(quietMs = 400, timeoutMs = 120000, since = resetAt) {
      return new Promise((resolve) => {
        const begin = performance.now();
        const check = () => {
          const now = performance.now();
          const last = Math.max(lastMutation, since);
          if (now - last >= quietMs || now - begin > timeoutMs) {
            const paint = frames.find((t) => t > last) ?? now;
            resolve({ lastMutation: last, paint, timedOut: now - begin > timeoutMs });
          } else setTimeout(check, 50);
        };
        setTimeout(check, 50);
      });
    },
    report(from = resetAt, to = performance.now()) {
      const lt = longTasks.filter((t) => t.start >= from - 1 && t.start <= to);
      const fs = frames.filter((t) => t >= from && t <= to);
      const gaps = fs.slice(1).map((t, i) => t - fs[i]).sort((a, b) => a - b);
      const ev = events.filter((e) => e.start >= from - 1 && e.start <= to).sort((a, b) => b.duration - a.duration);
      return {
        windowMs: round(to - from),
        longTasks: { count: lt.length, max: round(Math.max(0, ...lt.map((t) => t.duration))), total: round(lt.reduce((s, t) => s + t.duration, 0)), entries: lt, durations: lt.map((t) => round(t.duration)) },
        frames: { count: fs.length, p50: round(pct(gaps, 0.5)), p95: round(pct(gaps, 0.95)), max: round(gaps.at(-1) ?? 0), over50ms: gaps.filter((g) => g > 50).length },
        delivery: { pull: outbox.attached, ...delivery, pendingBytesNow: outbox.pendingBytes + (outbox.inFlight?.bytes ?? 0) },
        events: { count: ev.length, worst: round(ev[0]?.duration ?? 0), worstName: ev[0]?.name ?? null, top: ev.slice(0, 5).map((e) => ({ name: e.name, duration: round(e.duration), delay: round(e.delay), processing: round(e.processing) })) },
        markdownInstalls: mdInstalls - mdAtReset,
        draftMarkdownInstalls: draftInstalls - draftAtReset,
        historicalMarkdownInstalls: historicalInstalls - historicalAtReset,
        mutationRecords: mutations - mutationsAtReset,
      };
    },
    emit: emitEnvelope,
    /** Pushes ThreadItems on the requested thread (the long thread by default). */
    emitThread(items, threadId = THREAD) {
      const id = threadStreamId(threadId);
      if (id == null) throw new Error("thread stream not open");
      emitItems(id, items.map((item) => ({ stream: "thread", item })));
    },
    live(event) { this.emitThread([{ type: "live", event }]); },
    startReply(messageId = `live-${++liveSeq}`) {
      fixtureSessionActivity = "running";
      this.live({ event: "session", session: liveState().session });
      this.live({ event: "stream_started", message_id: messageId, role: "assistant" });
      return messageId;
    },
    delta(messageId, text, block = 0) { this.live({ event: "stream_delta", message_id: messageId, block, kind: "text", text }); },
    endReply(messageId) {
      this.live({ event: "stream_ended", message_id: messageId });
      fixtureSessionActivity = "idle";
      this.live({ event: "session", session: liveState().session });
    },
    /** Appends a durable assistant item (what lands after a draft finishes). */
    appendDurable(text = assistantMarkdown(totalPairs + 1)) {
      const it = item(totalPairs + 1, totalPairs + 1, { kind: "assistant", aborted: false, blocks: [{ type: "text", text }], model: "anthropic/claude-sonnet-4", usage: null }, 90);
      it.created_ms = Date.now();
      this.emitThread([{ type: "timeline", position: 2000 + itemSeq, item: it }]);
      return it.id;
    },
    /** Appends a durable assistant item with exact blocks, such as a finished tool call. */
    appendBlocks(blocks) {
      const it = item(totalPairs + 1, totalPairs + 1, { kind: "assistant", aborted: false, blocks, model: null, usage: null }, 90);
      it.created_ms = Date.now();
      this.emitThread([{ type: "timeline", position: 2000 + itemSeq, item: it }]);
      return it.id;
    },
    toolStarted(callId = `run-${++liveSeq}`, name = "bash") {
      this.live({ event: "tool_started", tool: { call_id: callId, name, arguments: { command: "cargo test" }, intent: "Running tests", output: "" } });
      return callId;
    },
    toolOutput(callId, output) { this.live({ event: "tool_output", call_id: callId, output }); },
    toolEnded(callId) { this.live({ event: "tool_ended", call_id: callId, is_error: false }); },
    sampleMarkdown: (i = 1) => assistantMarkdown(i),
  };

  // A working agent on the long thread, shaped like the integrator's turns:
  // each cycle streams thinking and tool arguments, persists the assistant
  // item, runs the tool with cumulative output and records its result in the
  // same item. Every sixth cycle adds a marker; with `prose` N, every Nth
  // cycle streams a text reply too (the default 0 is a deep-work stretch, in
  // which the newest work-log run only grows). `start` emits one event per
  // tick at `hz`; `replay` emits cycles at once (a thread that has been open,
  // working, for a long time).
  window.__noliPerf.agent = (() => {
    const perf = window.__noliPerf;
    const steps = [];
    const stats = { events: 0, items: 0, cycles: 0 };
    let timer = null, cycle = 0, position = 50_000, prose = 0;
    // Agent items are the thread's history too: a reopen (switching back)
    // must load them, like the server's snapshot would.
    const positions = new Map();
    let historyDirty = false;
    const durable = (id, body) => {
      const at = positions.get(id);
      const it = { id, binding_id: BINDING, on_path: true, turn_id: `turn-${totalPairs}`, entry_id: `entry-${id}`, created_ms: at === undefined ? Date.now() : allItems[at].created_ms, body };
      if (at === undefined) { positions.set(id, allItems.length); allItems.push(it); } else allItems[at] = it;
      historyDirty = true;
      perf.emitThread([{ type: "timeline", position: ++position, item: it }]);
      stats.items++;
    };
    /** Re-encodes the snapshot after agent work, outside measured windows (Rust encodes off the renderer). */
    const persist = () => { if (historyDirty) { historyDirty = false; refreshHistory(); } };
    const chunks = (text, count) => { const size = Math.max(1, Math.ceil(text.length / count)); const out = []; for (let at = 0; at < text.length; at += size) out.push(text.slice(at, at + size)); return out; };
    function enqueueCycle() {
      const n = ++cycle;
      const message = `agent-msg-${n}`, id = `agent-item-${n}`;
      const tool = integratorTool(`agent-call-${n}`, false);
      // Find indexes visible commands/paths/patterns, not hidden intent prose.
      const marker = `qualification-agent-cycle-${n}`;
      if (tool.arguments.command) tool.arguments.command = `printf '${marker}' && ${tool.arguments.command}`;
      if (tool.arguments.path) tool.arguments.path = `${marker}/${tool.arguments.path}`;
      if (tool.arguments.pattern) tool.arguments.pattern = `${marker} ${tool.arguments.pattern}`;
      const thinking = sized(int(250, 1100));
      const result = toolOutput(pick(FILES), resultChars());
      const blocks = [{ type: "thinking", text: thinking }, tool];
      steps.push(() => perf.live({ event: "stream_started", message_id: message, role: "assistant" }));
      for (const text of chunks(thinking, 16)) steps.push(() => perf.live({ event: "stream_delta", message_id: message, block: 0, kind: "thinking", text }));
      for (const text of chunks(JSON.stringify(tool.arguments), 5)) steps.push(() => perf.live({ event: "stream_delta", message_id: message, block: 1, kind: "tool_arguments", text }));
      steps.push(() => perf.live({ event: "stream_ended", message_id: message }));
      steps.push(() => durable(id, { kind: "assistant", aborted: false, blocks, model: "anthropic/claude-opus-4", response_id: null }));
      steps.push(() => perf.live({ event: "tool_started", tool: { call_id: tool.call_id, name: tool.name, arguments: tool.arguments, intent: tool.intent, output: "" } }));
      for (const end of [0.3, 0.7, 1]) steps.push(() => perf.live({ event: "tool_output", call_id: tool.call_id, output: result.slice(0, Math.round(result.length * end)) }));
      steps.push(() => perf.live({ event: "tool_ended", call_id: tool.call_id, is_error: false }));
      steps.push(() => durable(id, { kind: "assistant", aborted: false, blocks: [blocks[0], { ...tool, result: { is_error: false, text: result } }], model: "anthropic/claude-opus-4", response_id: null }));
      steps.push(() => perf.live({ event: "session", session: { ...liveState().session, context: { percent: 40 + (n % 50), tokens: 80000 + n * 100, window: 200000 } } }));
      if (n % 6 === 0) steps.push(() => durable(`agent-marker-${n}`, { kind: "marker", text: "Thinking: xhigh" }));
      if (prose && n % prose === 0) {
        const reply = `agent-reply-${n}`, text = assistantMarkdown(n).slice(0, 1500);
        steps.push(() => perf.live({ event: "stream_started", message_id: reply, role: "assistant" }));
        for (const part of chunks(text, 20)) steps.push(() => perf.live({ event: "stream_delta", message_id: reply, block: 0, kind: "text", text: part }));
        steps.push(() => perf.live({ event: "stream_ended", message_id: reply }));
        steps.push(() => durable(`agent-text-${n}`, { kind: "assistant", aborted: false, blocks: [{ type: "text", text }], model: "anthropic/claude-opus-4", response_id: null }));
      }
      steps.push(() => { stats.cycles++; });
    }
    const step = () => { if (!steps.length) enqueueCycle(); steps.shift()(); stats.events++; };
    const running = (on) => { fixtureSessionActivity = on ? "running" : "idle"; perf.live({ event: "session", session: liveState().session }); };
    return {
      start({ hz = 30, prose: every = 0 } = {}) {
        if (timer) return;
        prose = every;
        running(true);
        const period = 1000 / hz;
        let next = performance.now();
        const tick = () => { step(); next += period; timer = setTimeout(tick, Math.max(0, next - performance.now())); };
        tick();
      },
      /** Finishes the current cycle, then reports the agent idle. */
      stop() {
        clearTimeout(timer);
        timer = null;
        while (steps.length) { steps.shift()(); stats.events++; }
        running(false);
        persist();
      },
      async replay(cycles, { prose: every = 0 } = {}) {
        prose = every;
        running(true);
        for (let i = 0; i < cycles; i++) {
          enqueueCycle();
          while (steps.length) { steps.shift()(); stats.events++; }
          await new Promise(resolve => setTimeout(resolve, 0));
        }
        running(false);
        persist();
      },
      persist,
      stats: () => ({ ...stats, lastCall: stats.cycles ? `tool:agent-call-${stats.cycles}` : null }),
    };
  })();
})();
