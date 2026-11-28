import { expect, test } from "bun:test";
import { readFile } from "node:fs/promises";
import { compile, compileModule } from "svelte/compiler";
import { render } from "svelte/server";
import type { QueuedMessage, PromptDelivery, PromptState } from "@melonsmasher/noli-contracts";
import { QUEUE_PAGE_ROWS, QUEUE_PREVIEW_CHARS, QUEUE_PREVIEW_SCAN } from "../composer-queue";

const dataModule = (code: string) => `data:text/javascript;base64,${Buffer.from(code).toString("base64")}`;
const runtime = (path: string) => JSON.stringify(new URL(`../../../node_modules/svelte/src/${path}`, import.meta.url).href);
async function component(source: string, filename: string, replacements: [RegExp, string][] = []) {
  let code = compile(source, { filename, generate: "server", dev: false }).js.code
    .replace(/['"]svelte\/internal\/server['"]/g, runtime("internal/server/index.js"))
    .replace(/['"]svelte['"]/g, runtime("index-server.js"));
  for (const [pattern, replacement] of replacements) code = code.replace(pattern, replacement);
  // Production fragments are compiled at runtime, so a static import cannot name this module.
  return (await import(dataModule(code))).default;
}

const iconSource = await readFile(new URL("Icon.svelte", import.meta.url), "utf8");
let iconCode = compile(iconSource, { filename: "Icon.svelte", generate: "server", dev: false }).js.code
  .replace(/['"]svelte\/internal\/server['"]/g, runtime("internal/server/index.js"))
  .replace(/['"]@melonsmasher\/noli-presentation\/brand['"]/g, JSON.stringify(import.meta.resolve("@melonsmasher/noli-presentation/brand")));
const iconUrl = dataModule(iconCode);
const statusGlyphUrl = dataModule(compile(await readFile(new URL("StatusGlyph.svelte", import.meta.url), "utf8"), { filename: "StatusGlyph.svelte", generate: "server", dev: false }).js.code
  .replace(/['"]svelte\/internal\/server['"]/g, runtime("internal/server/index.js"))
  .replace(/['"]\.\/Icon\.svelte['"]/g, JSON.stringify(iconUrl)));
const composerSource = await readFile(new URL("Composer.svelte", import.meta.url), "utf8");
const queueStart = composerSource.indexOf("  {#if !child && (serverQueue.held || queueCount)}");
const queueEnd = composerSource.indexOf("  {#if todos.length", queueStart);
if (queueStart < 0 || queueEnd < queueStart) throw new Error("Missing production queue banner");
const pagingStart = composerSource.indexOf("  const visibleQueue =");
const pagingEnd = composerSource.indexOf("  const queueAvailable =", pagingStart);
if (pagingStart < 0 || pagingEnd < pagingStart) throw new Error("Missing production queue paging");
const queueComponent = await component(`<script>
  import Icon from "./Icon.svelte";
  import { imageUrl } from "@melonsmasher/noli-presentation/composer";
  import { queuePreview, QUEUE_PAGE_ROWS } from "../composer-queue";
  let { serverQueue = { revision: 0, items: [], held: null }, queueExpanded = true, queueLimit = QUEUE_PAGE_ROWS, queueAvailable = true, running = true, canSteer = true, editing = null, child = null, pendingIds = [] } = $props();
  const queueListId = $props.id();
  const queueCount = $derived(serverQueue.items.length);
${composerSource.slice(pagingStart, pagingEnd)}
  const draggingQueue = null, queueDropBefore = undefined, sending = false, reading = false, draft = { loading: false };
  const queueAction = () => {}, startQueueDrag = () => {}, moveQueued = () => {}, endEdit = () => {}, editQueued = () => {}, showMoreQueued = () => {};
  const store = { queuedPending: (id) => pendingIds.includes(id) };
</script>${composerSource.slice(queueStart, queueEnd)}`, "QueueBanner.svelte", [
  [/['"]\.\/Icon\.svelte['"]/g, JSON.stringify(iconUrl)],
  [/['"]@melonsmasher\/noli-presentation\/composer['"]/g, JSON.stringify(import.meta.resolve("@melonsmasher/noli-presentation/composer"))],
  [/['"]\.\.\/composer-queue['"]/g, JSON.stringify(new URL("../composer-queue.ts", import.meta.url).href)],
]);

const timelineSource = await readFile(new URL("TimelineItemView.svelte", import.meta.url), "utf8");
const labelsStart = timelineSource.indexOf("  const PROMPT_STATE_LABEL:");
const labelsEnd = timelineSource.indexOf("  // Disclosure state", labelsStart);
const promptStart = timelineSource.indexOf('  {@const body = item.body}', timelineSource.indexOf('{:else if item.body.kind === "prompt"}'));
const promptEnd = timelineSource.indexOf('{:else if item.body.kind === "user_message"}', promptStart);
if (labelsStart < 0 || labelsEnd < labelsStart || promptStart < 0 || promptEnd < promptStart) throw new Error("Missing production prompt body");
const markdownUrl = dataModule(compile('<script>let { source } = $props();</script><span>{source}</span>', { filename: "MarkdownStub.svelte", generate: "server", dev: false }).js.code.replace(/['"]svelte\/internal\/server['"]/g, runtime("internal/server/index.js")));
const promptComponent = await component(`<script lang="ts">
  import Icon from "./Icon.svelte";
  import Markdown from "./Markdown.svelte";
  import StatusGlyph from "./StatusGlyph.svelte";
  import type { PromptDelivery, PromptState } from "@melonsmasher/noli-contracts";
  import { deliveryLabel, promptStatus, type MessageAnnotation } from "@melonsmasher/noli-presentation/timeline";
  import { imageUrl } from "@melonsmasher/noli-presentation/composer";
  let { item, cancellable = false } = $props();
  const store = { canCancelPending: () => cancellable, cancelPending() {} };
  const clockTime = () => "12:00", onOpenBranch = null;
  const promptFolded = false, longPrompt = () => false, copyStatus = 'idle', copy = () => {}, promptText = item.body.text;
  let preview = null;
  ${timelineSource.slice(labelsStart, labelsEnd)}
</script>{#if item.body.kind === "prompt"}${timelineSource.slice(promptStart, promptEnd)}{/if}`, "PromptBody.svelte", [
  [/['"]\.\/Icon\.svelte['"]/g, JSON.stringify(iconUrl)],
  [/['"]\.\/StatusGlyph\.svelte['"]/g, JSON.stringify(statusGlyphUrl)],
  [/['"]@melonsmasher\/noli-presentation\/timeline['"]/g, JSON.stringify(import.meta.resolve("@melonsmasher/noli-presentation/timeline"))],
  [/['"]\.\/Markdown\.svelte['"]/g, JSON.stringify(markdownUrl)],
  [/['"]@melonsmasher\/noli-presentation\/composer['"]/g, JSON.stringify(import.meta.resolve("@melonsmasher/noli-presentation/composer"))],
]);

const image = { name: "screenshot.png", mime_type: "image/png", data: "AA==" };
const message: QueuedMessage = { id: "stable-queued-id", text: "**literal**\nnext line", context_source: null, images: [image], created_ms: 1, updated_ms: 1 };
const queueOf = (length: number, text = message.text) => Array.from({ length }, (_, index): QueuedMessage => ({ ...message, id: `queued-${index}`, text }));
const rows = (body: string) => body.match(/data-queued-id="/g)?.length ?? 0;

/** Characters that String text operations touch while `run` executes; slices count what they copy. */
function textWork<T>(run: () => T): { result: T; chars: number } {
  const proto = String.prototype;
  const { indexOf, includes, replace, trim, slice } = proto;
  let chars = 0;
  const scan = (text: string, search: string, from = 0) => {
    const at = Reflect.apply(indexOf, text, [search, from]) as number;
    chars += (at < 0 ? text.length : at + search.length) - from;
    return at;
  };
  Object.assign(proto, {
    indexOf(this: string, search: string, from?: number) { return scan(this, search, from); },
    includes(this: string, search: string, from?: number) { return scan(this, search, from) >= 0; },
    replace(this: string, ...args: unknown[]) { chars += this.length; return Reflect.apply(replace, this, args); },
    trim(this: string) { chars += this.length; return Reflect.apply(trim, this, []); },
    slice(this: string, ...args: unknown[]) { const copy = Reflect.apply(slice, this, args) as string; chars += copy.length; return copy; },
  });
  try { return { result: run(), chars }; }
  finally { Object.assign(proto, { indexOf, includes, replace, trim, slice }); }
}

// Run Composer's own paging state and actions in the client runtime; stubs stand in for the DOM and store.
async function pagingHarness() {
  const stateStart = composerSource.indexOf("  let queueExpanded = $state(true);");
  const stateEnd = composerSource.indexOf("  const queueAvailable =", stateStart);
  const actionsStart = composerSource.indexOf("  function moveQueued(");
  const actionsEnd = composerSource.indexOf("  function startQueueDrag(", actionsStart);
  if (stateStart < 0 || stateEnd < stateStart || actionsStart < 0 || actionsEnd < actionsStart) throw new Error("Missing production queue paging actions");
  const code = `import { QUEUE_PAGE_ROWS, queueMoveTarget } from ${JSON.stringify(new URL("../composer-queue.ts", import.meta.url).href)};
    export function mount(seed) {
      let api;
      const dispose = $effect.root(() => {
        const store = $state(seed);
        const resetKey = $derived(store.composerKey);
        const serverQueue = $derived(store.queued);
        const queueCount = $derived(serverQueue.items.length);
        const moves = [], focused = [];
        const queueAction = async (command, id, before) => { moves.push({ command, id, before }); };
        const tick = async () => {};
        const document = { activeElement: null };
        const CSS = { escape: (value) => value };
        const composerElement = { querySelector: (selector) => ({ focus() { focused.push(selector); } }) };
        ${composerSource.slice(stateStart, stateEnd)}
        ${composerSource.slice(actionsStart, actionsEnd)}
        api = {
          store, moves, focused,
          shown: () => visibleQueue.map(message => message.id),
          hidden: () => hiddenQueue,
          pageEndTarget: () => nextHiddenId,
          expanded: () => queueExpanded,
          collapse() { queueExpanded = false; },
          more(keyboard) { const control = {}; document.activeElement = keyboard ? control : null; return showMoreQueued({ currentTarget: control }); },
          move: moveQueued,
        };
      });
      return { api, dispose };
    }`;
  // Keep bare reactive reads such as "resetKey;" that subscribe effects.
  const js = new Bun.Transpiler({ loader: "ts", deadCodeElimination: false }).transformSync(code);
  const compiled = compileModule(js, { filename: "queue-paging.svelte.js", generate: "client", dev: false }).js.code;
  const internal = new URL("../../../node_modules/svelte/src/internal/client/index.js", import.meta.url).href;
  // Match the compiled client's file-URL imports; Bun's default Svelte entry is server-side.
  const { flush } = await import(internal);
  // This module is compiled from the current Composer source at runtime.
  const module = await import(dataModule(compiled.replace(/['"]svelte(?:\/internal\/client)?['"]/g, JSON.stringify(internal))));
  return { flush, mount(seed: unknown) { const mounted = module.mount(seed); flush(); return mounted; } };
}

test("queue banner renders literal keyed rows, attachments, count, keyboard reorder and visible Send now", () => {
  const body = render(queueComponent, { props: { serverQueue: { items: [message], held: null } } }).body;
  expect(body).toContain('aria-label="1 queued message"');
  expect(body).toContain('aria-expanded="true"');
  expect(body).toContain('data-queued-id="stable-queued-id"');
  expect(body).toContain('aria-keyshortcuts="ArrowUp ArrowDown"');
  expect(body).toContain('alt="screenshot.png"');
  expect(body).toMatch(/<img [^>]*alt="screenshot.png"[^>]*loading="lazy"[^>]*decoding="async"/);
  expect(body).not.toContain("<strong>");
  expect(body).toContain('aria-label="Send queued message now"');
  expect(body).toContain(">Send now</span>");
  expect(body).toContain('data-tooltip="Edit in the composer"');
  expect(body).toContain('data-tooltip="Remove from queue"');
});

test("provisional queued rows show Saving until durable admission without changing their identity", () => {
  const props = { serverQueue: { items: [message], held: null } };
  const provisional = render(queueComponent, { props: { ...props, pendingIds: [message.id] } }).body;
  expect(provisional).toContain('aria-busy="true"');
  expect(provisional).toContain('role="status">Saving…</span>');
  expect(provisional).toContain('data-queued-id="stable-queued-id"');
  const admitted = render(queueComponent, { props }).body;
  expect(admitted).not.toContain("Saving…");
  expect(admitted).toContain('data-queued-id="stable-queued-id"');
});

test("collapsed queues mount no rows, images or paging while held Resume stays available", () => {
  const body = render(queueComponent, { props: { serverQueue: { items: queueOf(100), held: "restarted" }, queueExpanded: false } }).body;
  expect(body).toContain('aria-label="100 queued messages"');
  expect(body).toContain('aria-expanded="false"');
  expect(body).not.toContain("aria-controls");
  expect(body).not.toContain("<ol");
  expect(rows(body)).toBe(0);
  expect(body).not.toContain("<img");
  expect(body).not.toContain("more queued messages");
  expect(body).toContain("Resume</button>");
  expect(body).toContain("a server restart");
});

test("a full queue of huge prompts mounts one page and bounds preview text work", () => {
  const huge = `${"queued words\n".repeat(1 << 17)}tail`;
  const { result: body, chars } = textWork(() => render(queueComponent, { props: { serverQueue: { items: queueOf(100, huge), held: null } } }).body);
  expect(rows(body)).toBe(QUEUE_PAGE_ROWS);
  expect(body.match(/<img /g)).toHaveLength(QUEUE_PAGE_ROWS);
  expect(body).toContain(`aria-label="Reorder queued message ${QUEUE_PAGE_ROWS}"`);
  expect(body).not.toContain(`aria-label="Reorder queued message ${QUEUE_PAGE_ROWS + 1}"`);
  expect(body).toContain('aria-label="+80 more queued messages, show 20"');
  expect(body).toContain("+80 more</button>");
  const previews = [...body.matchAll(/<div class="q-text[^"]*">(?:<!---->)?([^<]*)<\/div>/g)].map(match => match[1]!);
  expect(previews).toHaveLength(QUEUE_PAGE_ROWS);
  for (const preview of previews) expect(preview.length).toBeLessThanOrEqual(QUEUE_PREVIEW_CHARS + 1);
  // One unbounded row would read the whole prompt; each mounted row reads a few windows.
  expect(chars).toBeLessThan(huge.length);
  expect(chars).toBeLessThan(QUEUE_PAGE_ROWS * 8 * QUEUE_PREVIEW_SCAN);
});

test("queue pages reveal at most one page and stop at the full queue", () => {
  const items = queueOf(95);
  for (const [queueLimit, shown] of [[QUEUE_PAGE_ROWS, 20], [40, 40], [80, 80], [100, 95]] as const) {
    const body = render(queueComponent, { props: { serverQueue: { items, held: null }, queueLimit } }).body;
    const hidden = items.length - shown;
    expect(rows(body)).toBe(shown);
    expect(body).toContain(`aria-label="Reorder queued message ${shown}"`);
    if (hidden) expect(body).toContain(`aria-label="+${hidden} more queued messages, show ${Math.min(hidden, QUEUE_PAGE_ROWS)}"`);
    else expect(body).not.toContain("more queued messages");
  }
});

test("paging actions grow one page per action, keep reorder in full order and reset per thread", async () => {
  const harness = await pagingHarness();
  const ids = queueOf(100).map(item => item.id);
  const { api, dispose } = harness.mount({ composerKey: "machine/first", queued: { revision: 1, items: queueOf(100), held: null } });
  try {
    expect(api.shown()).toEqual(ids.slice(0, 20));
    // Dropping below the last mounted row inserts ahead of the unmounted rows, not at the queue tail.
    expect(api.pageEndTarget()).toBe(ids[20]);
    for (let shown = 20; shown < 100; shown += 20) {
      await api.more(false); harness.flush();
      expect(api.shown()).toEqual(ids.slice(0, shown + 20));
    }
    expect(api.hidden()).toBe(0);
    expect(api.pageEndTarget()).toBeNull();
    expect(api.focused).toEqual([]);

    api.collapse(); harness.flush();
    api.store.composerKey = "machine/second"; harness.flush();
    expect(api.expanded()).toBe(true);
    expect(api.shown()).toEqual(ids.slice(0, 20));

    for (let shown = 20; shown < 100; shown += 20) { await api.more(true); harness.flush(); }
    // Keyboard paging loses its control on the last page, so focus lands on the first revealed row.
    expect(api.focused).toEqual(['[data-queued-id="queued-80"] .q-grip']);

    api.store.composerKey = "machine/third"; harness.flush();
    api.move(ids[19], 20); harness.flush();
    expect(api.moves.at(-1)).toEqual({ command: "queued.move", id: ids[19], before: ids[21] });
    expect(api.shown()).toEqual(ids.slice(0, 21));
    api.move(ids[5], 4); harness.flush();
    expect(api.moves.at(-1)).toEqual({ command: "queued.move", id: ids[5], before: ids[4] });
    expect(api.shown()).toHaveLength(21);
    api.move(ids[0], -1);
    expect(api.moves).toHaveLength(2);
  } finally { dispose(); }
});

test("native outbox messages never create editable queue rows or duplicate timeline notifications", () => {
  const body = render(queueComponent, { props: {} }).body;
  expect(body).not.toContain('class="queue"');
  expect(composerSource).not.toContain("store.pendingQueued");
  expect(composerSource).not.toContain("store.composerQueue");
  expect(composerSource).not.toContain("store.removeQueued");
  expect(composerSource).not.toContain("store.promoteQueued");
});

test("queue actions respect offline and unavailable steer state and edits remain marked", () => {
  const body = render(queueComponent, { props: { serverQueue: { items: [message], held: null }, queueAvailable: false, running: false, editing: { id: message.id } } }).body;
  expect(body).toContain('aria-current="true"');
  expect(body).toContain('aria-label="Cancel editing queued message"');
  expect(body).toMatch(/<button[^>]*aria-label="Send queued message now"[^>]*disabled/);
  expect(body).toMatch(/<button[^>]*aria-label="Remove queued message"[^>]*disabled/);
  expect(body).toContain('data-tooltip="There is no running turn to steer"');
});

function prompt(delivery: PromptDelivery, state: PromptState, cancellable: boolean) {
  return render(promptComponent, { props: { item: { id: "pending-id", entry_id: null, created_ms: 1, body: { kind: "prompt", text: "keep my input", delivery, state } }, cancellable } }).body;
}

test("pending prompts and steers expose the store-owned cancellation boundary", () => {
  for (const delivery of ["prompt", "steer", "follow_up"] as const) {
    expect(prompt(delivery, "pending", true)).toContain('aria-label="Cancel pending message"');
    expect(prompt(delivery, "pending", false)).not.toContain('aria-label="Cancel pending message"');
    expect(prompt(delivery, "delivering", false)).toContain('data-status="running" aria-label="Delivering"');
    expect(prompt(delivery, "delivering", false)).not.toContain('aria-label="Cancel pending message"');
    expect(prompt(delivery, "sent", false)).not.toContain('aria-label="Cancel pending message"');
    const cancelled = prompt(delivery, "cancelled", false);
    expect(cancelled).toContain("Cancelled before it was delivered");
    expect(cancelled).toContain("keep my input");
    expect(cancelled).not.toContain('aria-label="Delivered to the agent"');
    expect(cancelled).not.toContain('aria-busy="true"');
  }
});

test("a steer's marker claims delivery only once it was sent", () => {
  // The marker names the kind (Steer, Follow-up); its tooltip and hidden text say how it reached the agent.
  const marker = (body: string, label: string) => { expect(body).toContain(`data-tooltip="${label}"`); expect(body).toContain(`: ${label}</span>`); };
  marker(prompt("steer", "pending", false), "Steering the agent while it works");
  marker(prompt("steer", "sent", false), "Steered the agent while it worked");
  for (const state of ["failed", "cancelled", "unknown"] as const) {
    const body = prompt("steer", state, false);
    marker(body, "A message to steer the agent");
    expect(body).not.toContain("Steered");
  }
  marker(prompt("follow_up", "sent", false), "Queued as a follow-up");
  marker(prompt("follow_up", "failed", false), "A follow-up message");
});
