// #333: opening a thread lands on its newest item and keeps following it.
// The real app against the synthetic IPC backend, never a native installation,
// in Chromium (Bun.WebView), in Chromium laying out the way WebKit does, and in
// WebKit itself: Playwright's, from app/scripts/qualification, when installed
// (`bun install --cwd app/scripts/qualification && bunx --cwd
// app/scripts/qualification playwright install webkit`). NOLI_BROWSER_WEBKIT=1
// makes the WebKit run required.
//
// The project has a GitLab remote, as a real one does. Its Git state arrives
// after the thread opens, and every mounted message renders again with forge
// links: Markdown takes each code block and table out and puts it back in a
// wrapper. WebKit lays out in between, so the end of a timeline pinned there
// is briefly higher, and the engine reports the scroll to it after the
// message is whole again.
import { afterAll, expect, test } from "bun:test";
import { createServer } from "vite";
import { createRequire } from "node:module";
import { resolve } from "node:path";

const required = process.env.NOLI_BROWSER_TESTS_REQUIRED === "1";
const webkitRequired = process.env.NOLI_BROWSER_WEBKIT === "1";
const app = resolve(import.meta.dir, "../..");
const server = await createServer({ configFile: resolve(app, "vite.config.ts"), server: { host: "127.0.0.1", port: 0 }, clearScreen: false, logLevel: "error" });
await server.listen();
const address = server.httpServer!.address();
if (!address || typeof address === "string") throw new Error("Missing browser fixture address");
const origin = `http://127.0.0.1:${address.port}`;

// A thread of finished turns: each folds to its final answer, which has a
// code block and a table for the forge links to wrap again.
const folded: unknown[] = [];
for (let turn = 1; turn <= 10; turn++) {
  const add = (seconds: number, body: unknown) => folded.push({ id: `fold-${turn}-${seconds}`, binding_id: "binding-folded", on_path: true, turn_id: `turn-${turn}`, entry_id: `entry-${turn}-${seconds}`, created_ms: 1700000000000 + turn * 100000 + seconds * 1000, body });
  const answer = (text: string) => ({ kind: "assistant", model: "fixture/model", aborted: false, error: null, blocks: [{ type: "text", text }] });
  add(0, { kind: "user_message", text: `Prompt ${turn}` });
  add(1, answer(`Looking into part ${turn}. ` + "The investigation reads several files first. ".repeat(12)));
  add(4, { kind: "assistant", model: null, aborted: false, error: null, blocks: [{ type: "tool_call", name: "read", call_id: `read-${turn}`, arguments: { path: `src/part-${turn}.ts` }, result: { is_error: false, text: "export const part = 1;" } }] });
  add(20, answer(`Final answer ${turn}, fixed in !${turn} for #${turn + 40}.\n\n\`\`\`ts\n${"export const value = compute(row, index);\n".repeat(14)}\`\`\`\n\n| File | Change |\n| --- | --- |\n${"| src/part.ts | Reads the row once |\n".repeat(6)}\nThe tests pass.`));
  add(22, { kind: "turn_ended", end: "completed", error: null, retryable: false });
}
// An agent-heavy thread, as the owner's are: sub-agents started across its
// history, three still running. With `?agents`, the page reports their
// progress every 100-500 ms and IRC-style messages arrive (see `observe`),
// and the project has no remote, so no forge links re-render anything.
const T0 = Date.UTC(2026, 8, 1, 9, 0, 0);
const subagent = (id: string, turn: number, running: boolean) => ({ id, agent: id, parent_id: "main", kind: "sub", state: running ? "running" : "idle", status: running ? "running" : "completed", tokens: 1000, cost: 0, tool_count: 3, duration_ms: 30000, created_at: T0 + turn * 180_000 + 5000 });
const agents = [
  { id: "main", agent: "main", kind: "main", state: "running", status: "running", tokens: 0, cost: 0, tool_count: 0, duration_ms: 0, created_at: T0 },
  subagent("scout-1", 20, false), subagent("worker-2", 40, false), subagent("review-3", 55, true), subagent("worker-4", 65, true), subagent("worker-5", 69, true),
];
const fixture = `window.__NOLI_FIXTURE__ = Object.assign(${JSON.stringify({ repository: { forge: "gitlab", host: "git.example.com", path: "fixture/noli" }, gitDelay: 150, threads: { "thread-folded": { title: "Folded fixture", items: folded } } })}, new URLSearchParams(location.search).has("agents") ? ${JSON.stringify({ repository: null, agents })} : {});\n`
  + await Bun.file(resolve(app, "scripts/background-profile/ipc.js")).text();
const probe = String.raw`(() => {
  const frames = requestAnimationFrame.bind(window);
  // WebKit lays out while a row rewrites its DOM in place: after a node in the
  // rows is removed and before what replaces it is in. Chrome lays out once
  // per frame; ?layout=webkit makes it lay out the way WebKit does.
  if (new URLSearchParams(location.search).get("layout") === "webkit") {
    const scroller = (node) => node?.closest?.(".thread .rows") ? document.querySelector(".thread .scroll") : null;
    for (const [proto, name] of [[Element.prototype, "remove"], [Element.prototype, "replaceWith"], [Node.prototype, "removeChild"]]) {
      const original = proto[name];
      proto[name] = function (...args) {
        const el = scroller(name === "removeChild" ? args[0] : this);
        const result = original.apply(this, args);
        if (el) void el.scrollHeight;
        return result;
      };
    }
    const html = Object.getOwnPropertyDescriptor(Element.prototype, "innerHTML");
    Object.defineProperty(Element.prototype, "innerHTML", { ...html, set(value) {
      const el = scroller(this);
      if (el) { html.set.call(this, ""); void el.scrollHeight; }
      html.set.call(this, value);
    } });
  }
  window.__open333 = {
    async frames(count = 1) { for (let i = 0; i < count; i++) { const next = Promise.withResolvers(); frames(next.resolve); await next.promise; } },
    // By time, not frames: a loaded machine renders few frames while the dev server compiles the app.
    async until(check, what) { for (const end = performance.now() + 60000; performance.now() < end;) { if (check()) return; await this.frames(1); } throw new Error("Fixture never showed " + what); },
    /** Selects a thread (sidebar click, sidebar Enter, or the store call a notification or deep link makes), waits for its rows and its forge links, then lets the timeline settle. */
    async open(key, select = "click", forge = true) {
      // The app's own store module, by its absolute URL: WebKit evaluates this without a base URL.
      const { store } = await import(new URL("/src/lib/store.svelte.ts", location.href).href);
      const row = () => document.querySelector('[data-thread-key="' + key + '"] .row-hit');
      await this.until(row, key);
      if (select === "click") row().click();
      else if (select === "key") { row().focus(); row().dispatchEvent(new KeyboardEvent("keydown", { key: "Enter", bubbles: true, cancelable: true })); }
      else { store.view = "inbox"; void store.openThread(key.slice(0, key.indexOf("/")), key.slice(key.indexOf("/") + 1)); }
      await this.until(() => store.open?.key === key && document.querySelector(".thread .row-slot"), "the rows of " + key);
      if (forge) await this.until(() => store.repositoryReferenceContext, "the forge links of " + key);
      await this.frames(24);
    },
    /** Where the reader is: distance from the end, whether the newest row is mounted and in view, and whether Scroll to bottom shows. */
    state() {
      const el = document.querySelector(".thread .scroll"), rows = el.querySelector(".rows");
      const last = rows.lastElementChild, view = el.getBoundingClientRect(), box = last.getBoundingClientRect();
      const gap = Math.round(el.scrollHeight - el.scrollTop - el.clientHeight);
      return { atEnd: gap <= 1, gap, top: Math.round(el.scrollTop), newest: last.classList.contains("row-slot") && box.top < view.bottom && box.bottom <= view.bottom + 1, jump: !!document.querySelector('[aria-label="Scroll to bottom"]') };
    },
    /** Capture frames during resize delivery, before paint. A later task may
     * already see the next live report, before that report's follow work. */
    painted(sample) {
      const marker = document.createElement("div");
      marker.style.cssText = "position:fixed;left:-10000px;top:0;width:1px;height:1px;contain:strict;pointer-events:none";
      document.body.append(marker);
      let state = null, frame = 0, size = 1, active = true;
      // Created after the mounted conversation's observers. Observe the rows
      // too, so another resize-delivery pass replaces the snapshot before paint.
      const observer = new ResizeObserver(() => { state = this.state(); });
      observer.observe(marker);
      observer.observe(document.querySelector(".thread .rows"));
      observer.observe(document.querySelector(".thread .scroll"));
      const next = () => {
        if (state) sample(state);
        if (!active) return;
        state = null;
        marker.style.height = (size = size === 1 ? 2 : 1) + "px";
        frame = frames(next);
      };
      frame = frames(next);
      return () => { active = false; cancelAnimationFrame(frame); observer.disconnect(); marker.remove(); };
    },
    paintedState() {
      const result = Promise.withResolvers();
      const stop = this.painted(state => { stop(); result.resolve(state); });
      return result.promise;
    },
    /**
     * Sub-agent progress every 100-500 ms, a sub-agent finishing and another
     * starting now and then, and every fifth report an IRC message between
     * two of them in OMP's relay envelope, which the timeline groups into an
     * exchange. Reports go to whichever of the thread's streams is open.
     */
    observe(threadId) {
      const agents = ${JSON.stringify(agents)};
      const delays = [100, 260, 420, 500, 180, 340];
      let n = 0;
      const report = () => {
        n++;
        const perf = window.__noliPerf;
        let stream = null;
        for (const [id, s] of perf.backend.streams) if (s.request.stream === "thread" && s.request.thread_id === threadId) stream = id;
        if (stream != null) {
          for (const agent of agents) if (agent.status === "running") { agent.tokens += 137; agent.tool_count += n % 3 === 0 ? 1 : 0; agent.duration_ms += 250; agent.current_tool = "read-" + n; }
          if (n % 23 === 0) {
            const done = agents.filter(agent => agent.status === "running")[0];
            if (done) { done.status = "completed"; done.state = "idle"; delete done.current_tool; }
            agents.push({ ...agents[1], id: "late-" + n, agent: "late-" + n, status: "running", state: "running", created_at: Date.now() });
          }
          const items = [{ stream: "thread", item: { type: "live", event: { event: "subagents", agents: structuredClone(agents) } } }];
          const relay = "[IRC \u0060review-3\u0060 → \u0060worker-4\u0060]\n\nProgress update " + n + ": the reader tests pass, moving on to the pager.";
          if (n % 5 === 0) items.push({ stream: "thread", item: { type: "timeline", position: 90000 + n, item: { id: "irc-" + n, binding_id: "binding-1", on_path: true, turn_id: null, entry_id: "irc-entry-" + n, created_ms: Date.now(), body: { kind: "marker", text: relay } } } });
          perf.backend.emitItems(stream, items);
        }
        setTimeout(report, delays[n % delays.length]);
      };
      report();
    },
    /**
     * Watches every painted frame for ms after an open. Samples are captured
     * after the timeline's resize/follow work, then consumed next frame; live
     * reports arriving between frames cannot change the recorded geometry.
     * Counts Scroll to bottom and consecutive frames away from the end (one
     * frame may paint content that arrived after its pin; the next must be at
     * the end again). Also reports applied sub-agent reports and IRC exchanges.
     */
    async watch(ms) {
      const { store } = await import(new URL("/src/lib/store.svelte.ts", location.href).href);
      const tokens = () => (store.live?.subagents ?? []).reduce((sum, agent) => sum + agent.tokens, 0);
      const irc = () => store.timeline.filter(item => item.id.startsWith("irc-")).length;
      const before = { tokens: tokens(), irc: irc() };
      const result = { frames: 0, detached: 0, away: 0, worstGap: 0 };
      let wasAway = false;
      const watched = Promise.withResolvers(), end = performance.now() + ms;
      const stop = this.painted(({ gap, jump }) => {
        result.frames++;
        if (jump) result.detached++;
        if (gap > 1 && wasAway) result.away++;
        wasAway = gap > 1;
        result.worstGap = Math.max(result.worstGap, gap);
        if (performance.now() >= end) { stop(); watched.resolve(); }
      });
      await watched.promise;
      const exchanges = document.querySelectorAll('.thread .row-slot[data-row-id^="exchange:"]').length;
      return { ...result, reports: tokens() > before.tokens, ircApplied: irc() - before.irc, exchanges };
    },
  };
})();`;

/** Navigation and page scripts, whichever browser runs them. */
interface Browser { load(query: string): Promise<void>; run<T>(body: string): Promise<T>; close(): void }

let chrome: Bun.WebView | null = null;
try {
  const noSandbox = process.env.NOLI_BROWSER_NO_SANDBOX === "1" && process.getuid?.() === 0;
  // Ignore host Reduce Motion settings (e.g. GitHub macOS runners).
  chrome = new Bun.WebView({ backend: { type: "chrome", url: false, path: process.env.BUN_CHROME_PATH || undefined, argv: [...(noSandbox ? ["--no-sandbox"] : []), "--force-prefers-no-reduced-motion"] }, width: 1440, height: 900 });
  await chrome.navigate("about:blank");
  await chrome.cdp("Page.addScriptToEvaluateOnNewDocument", { source: fixture + "\n" + probe });
} catch (error) {
  if (required) { await server.close(); throw error; }
  console.warn(`Skipping Chromium thread opening tests: ${String(error)}`);
  chrome = null;
}
const chromium: Browser | null = chrome && {
  async load(query) { await chrome!.navigate(`${origin}/?${query}`); },
  run: <T>(body: string) => chrome!.evaluate<T>(`(async () => { const p = window.__open333; ${body} })()`),
  close() { chrome!.close(); },
};

// Playwright is the qualification package's dependency, not the app's, and may
// not be installed: it is resolved there at run time, so its types are local.
interface PlaywrightPage { goto(url: string): Promise<unknown>; evaluate<T>(expression: string): Promise<T> }
interface PlaywrightBrowser { newContext(options: { viewport: { width: number; height: number } }): Promise<{ addInitScript(script: { content: string }): Promise<void>; newPage(): Promise<PlaywrightPage> }>; close(): Promise<void> }
let webkitBrowser: PlaywrightBrowser | null = null;
try {
  const playwright = createRequire(resolve(app, "scripts/qualification/package.json"))("playwright") as { webkit: { launch(): Promise<PlaywrightBrowser> } };
  webkitBrowser = await playwright.webkit.launch();
} catch (error) {
  if (webkitRequired) { chromium?.close(); await server.close(); throw error; }
  console.warn(`Skipping WebKit thread opening tests (install app/scripts/qualification and its WebKit): ${String(error)}`);
}
const context = await webkitBrowser?.newContext({ viewport: { width: 1440, height: 900 } });
await context?.addInitScript({ content: fixture + "\n" + probe });
const page = await context?.newPage();
const webkit: Browser | null = page ? {
  async load(query) { await page.goto(`${origin}/?${query}`); },
  run: <T>(body: string) => page.evaluate<T>(`(async () => { const p = window.__open333; ${body} })()`),
  close() { void webkitBrowser!.close(); },
} : null;
afterAll(async () => { chromium?.close(); webkit?.close(); await server.close(); });

/** Where the reader is after opening; `top` and `gap` only matter to explicit targets. */
type Reader = { atEnd: boolean; newest: boolean; jump: boolean; top: number; gap: number };
const latest = { atEnd: true, newest: true, jump: false };

// The emulated run lays Chromium out the way WebKit does; the WebKit run is the engine itself, unshimmed.
for (const [name, browser, emulate] of [["Chromium", chromium, false], ["Chromium with WebKit layout timing", chromium, true], ["WebKit", webkit, false]] as const) {
  const layout = emulate ? "&layout=webkit" : "";
  test.skipIf(!browser)(`sidebar, keyboard, switching back and Settings open short, long and folded threads on their newest item in ${name}`, async () => {
    const opened: Record<string, typeof latest> = {};
    const check = async (label: string, body: string) => {
      await browser!.run(body);
      const { atEnd, newest, jump } = await browser!.run<Reader>("return p.state();");
      opened[label] = { atEnd, newest, jump };
    };
    await browser!.load(`replies=60&older=10&backgroundThreads=1&seed=7${layout}`);
    await check("short", `await p.open("local/thread-short-1");`);
    await check("long", `await p.open("local/thread-long");`);
    await check("folded", `await p.open("local/thread-folded");`);
    await check("keyboard", `await p.open("local/thread-short-2", "key");`);
    await check("notification", `await p.open("local/thread-short-1", "store");`);
    await check("long again", `await p.open("local/thread-long");`);
    await check("after Settings", `document.querySelector('[data-view="settings"]').click(); await p.frames(12); document.querySelector('[data-view="settings"]').click(); await p.frames(24);`);
    // Following, not just landing: a reply streams in below.
    await check("streaming", String.raw`const id = window.__noliPerf.startReply("open-333"); for (let i = 0; i < 6; i++) { window.__noliPerf.delta(id, "A reply arriving after the thread opened.\n\n".repeat(4)); await p.frames(4); } await p.frames(12);`);
    // Every path at once, so a failure names each one that missed.
    expect(opened).toEqual(Object.fromEntries(Object.keys(opened).map(label => [label, latest])));
  }, 120000);

  test.skipIf(!browser)(`the long-thread fixture opens on its newest item in ${name}`, async () => {
    await browser!.load(`shape=integrator&backgroundThreads=0&seed=7${layout}`);
    await browser!.run(`await p.open("local/thread-long");`);
    const { atEnd, newest, jump } = await browser!.run<Reader>("return p.state();");
    expect({ atEnd, newest, jump }).toEqual(latest);
  }, 120000);

  // Sub-agent reports re-derive the conversation's rows (cards, folds) many
  // times a second, and IRC exchanges between sub-agents arrive, before and
  // after the first pin. A rewrite that leaves the end briefly higher must
  // not count as the reader leaving: not on the first open, and not on a
  // return after the reader had scrolled up. Each open must settle on the
  // newest item and stay there, following, on every painted frame of the
  // next three seconds of reports.
  test.skipIf(!browser)(`an agent-heavy live thread opens on its newest item and keeps following in ${name}`, async () => {
    type Watch = { frames: number; detached: number; away: number; worstGap: number; reports: boolean; ircApplied: number; exchanges: number };
    const opened: Record<string, { settled: typeof latest; detached: number; away: number }> = {};
    const watched: Watch[] = [];
    const check = async (label: string, body: string) => {
      await browser!.run(body);
      // Put a real streamed row into the boundary that raced on loaded CI:
      // the animation callback has run, but resize/follow work has not yet.
      const { atEnd, newest, jump } = await browser!.run<Reader>(String.raw`const id = window.__noliPerf.startReply("late-open"); window.__noliPerf.delta(id, "A live update before the frame is painted.\n".repeat(50)); await p.frames(); return await p.paintedState();`);
      const watch = await browser!.run<Watch>("return await p.watch(3000);");
      opened[label] = { settled: { atEnd, newest, jump }, detached: watch.detached, away: watch.away };
      watched.push(watch);
    };
    await browser!.load(`replies=60&older=10&backgroundThreads=1&seed=7&agents${layout}`);
    await browser!.run(`p.observe("thread-long");`);
    await check("first open", `await p.open("local/thread-long", "click", false);`);
    await browser!.run(String.raw`const el = document.querySelector(".thread .scroll"); el.dispatchEvent(new WheelEvent("wheel", { deltaY: -400, bubbles: true })); el.scrollTop -= 1500; await p.frames(12);`);
    await check("back after scrolling up", `await p.open("local/thread-short-1", "click", false); await p.open("local/thread-long", "click", false);`);
    expect(opened).toEqual(Object.fromEntries(Object.keys(opened).map(label => [label, { settled: latest, detached: 0, away: 0 }])));
    // The interval was live: sub-agent reports and IRC messages were applied, and the messages reached the timeline as an exchange.
    for (const watch of watched) {
      expect(watch.frames).toBeGreaterThan(10);
      expect(watch.reports).toBe(true);
      expect(watch.ircApplied).toBeGreaterThan(0);
      expect(watch.exchanges).toBeGreaterThan(0);
    }
    // A genuine painted departure must still be visible to the sampler.
    const left = await browser!.run<Watch>(String.raw`const el = document.querySelector(".thread .scroll"); el.dispatchEvent(new WheelEvent("wheel", { deltaY: -400, bubbles: true })); el.scrollTop -= 1500; return await p.watch(150);`);
    expect(left.detached).toBeGreaterThan(0);
    expect(left.away).toBeGreaterThan(0);
  }, 120000);

  // An explicit target is the exception: it lands where it points and stays
  // there while output arrives, floor or no floor.
  for (const [target, go] of [
    ["turn navigation", `document.querySelector('[aria-label="Previous turn"]').click();`],
    ["find", `window.dispatchEvent(new KeyboardEvent("keydown", { key: "f", metaKey: true, bubbles: true })); await p.frames(6); const input = document.querySelector(".find-bar input"); input.value = "Reply #12."; input.dispatchEvent(new Event("input", { bubbles: true }));`],
    ["a source link", `const { store } = await import(new URL("/src/lib/store.svelte.ts", location.href).href); window.dispatchEvent(new CustomEvent("noli-context-source", { detail: { source: { machineId: "local", threadId: "thread-long", itemId: store.timeline[4].id } } }));`],
  ] as const) test.skipIf(!browser)(`${target} still leaves the newest item after opening in ${name}`, async () => {
    await browser!.load(`replies=60&older=10&backgroundThreads=1&seed=7${layout}`);
    await browser!.run(`await p.open("local/thread-long");`);
    const landed = await browser!.run<Reader>(`${go} await p.frames(24); return p.state();`);
    const after = await browser!.run<Reader>(String.raw`const id = window.__noliPerf.startReply("target-333"); for (let i = 0; i < 4; i++) { window.__noliPerf.delta(id, "Output below the reader.\n\n".repeat(4)); await p.frames(4); } await p.frames(12); return p.state();`);
    expect(landed.gap).toBeGreaterThan(200);
    expect(landed.jump).toBe(true);
    expect(after.top).toBe(landed.top);
    expect(after.jump).toBe(true);
  }, 120000);
}
