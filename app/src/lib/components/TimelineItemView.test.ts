import { afterEach, expect, jest, test } from "bun:test";
import { readFile } from "node:fs/promises";
import { compile, compileModule } from "svelte/compiler";
import { render } from "svelte/server";
import type { GatewayRequest, LiveUsage, MessageUsage, StreamEvent, UsageTotals } from "@melonsmasher/noli-contracts";
import { gatewayFor, type MachineGateway } from "../gateway.svelte";
import { streamRouter } from "../stream-router";

const real = { open: streamRouter.open, close: streamRouter.close };
afterEach(() => { Object.assign(streamRouter, real); jest.useRealTimers(); });

function totals(cents: number, completeness: "complete" | "partial" = "complete"): UsageTotals {
  const token = { value: cents * 100, quality: "reported" as const, completeness };
  const money = { usd: cents / 100, quality: "reported" as const, completeness };
  return {
    interval: null, requests: 1, attempts: 1, failures: 0,
    input: { ...token }, output: { ...token }, cache_read: { ...token }, cache_write: { ...token }, reasoning: { ...token },
    api_charges_usd: { ...money }, subscription_value_usd: { usd: 0, quality: "estimated", completeness: "complete" }, ttft_p50_ms: null, latency_p50_ms: null,
  };
}

/** Run TimelineItemView's footer derivations against the real Gateway cache, recording every rendered cost. A row without `copyAnswer` is intermediate prose. */
async function footerHarness(gateway: MachineGateway, responseId: string, final = true) {
  const source = await readFile(new URL("./TimelineItemView.svelte", import.meta.url), "utf8");
  // The harness reads the same values the footer template renders.
  expect(source).toContain(`{#if messageUsage && messageCost}<span class="message-cost" data-tooltip={messageCostDetail}`);
  // The partial note is persistent text, not only a hover tooltip, so screen readers always read it.
  expect(source).toContain(`>{messageCost}{#if messageCostNote}<span class="visually-hidden">. {messageCostNote}</span>{/if}</span>{/if}`);
  const start = source.indexOf("  const responseId = $derived(");
  const end = source.indexOf("</script>", start);
  expect(start).toBeGreaterThan(0);
  const metrics = import.meta.resolve("@melonsmasher/noli-presentation/metrics");
  const code = `
    import { messageCostLabel, partialCostNote, tokens } from ${JSON.stringify(metrics)};
    export function mount(seed) {
      let api;
      const dispose = $effect.root(() => {
        const { machineId, threadId, item, copyAnswer } = seed;
        const gatewayFor = () => seed.gateway;
        ${source.slice(start, end)}
        const rendered = () => messageUsage && messageCost ? messageCost : "";
        const detail = () => messageCostDetail;
        // The footer's accessible text: the visible amount plus its visually hidden partial note.
        const spoken = () => messageUsage && messageCost ? messageCost + (messageCostNote ? ". " + messageCostNote : "") : "";
        // The footer's text, as Svelte would patch it: one entry per rendered change.
        const shown = $derived(rendered());
        const log = [];
        $effect(() => { log.push(shown); });
        api = { rendered, detail, spoken, log };
      });
      return { api: () => api, dispose };
    }
  `;
  const javascript = new Bun.Transpiler({ loader: "ts" }).transformSync(code);
  const compiled = compileModule(javascript, { filename: "message-footer.svelte.js", generate: "client", dev: false }).js.code;
  // Share the runtime instance the Gateway store was compiled against so its state is tracked;
  // the compiled footer module is generated at runtime, so neither import can be static.
  const internal = import.meta.resolve("svelte/internal/client");
  const { flush } = await import(internal);
  const module = await import(`data:text/javascript;base64,${Buffer.from(compiled.replace(/['"]svelte\/internal\/client['"]/g, JSON.stringify(internal))).toString("base64")}`);
  const item = { id: "item", body: { kind: "assistant", blocks: [{ type: "text", text: "Done." }], model: "anthropic/claude-opus-5-5", response_id: responseId, aborted: false, error: null } };
  const mounted = module.mount({ gateway, machineId: gateway.machineId, threadId: "thread", item, copyAnswer: final ? () => "Done." : null });
  flush();
  return { ...mounted.api(), dispose: mounted.dispose, flush };
}

/** A mounted footer over a real Gateway whose stream and `usage.messages` the test drives. */
async function footerScenario(machineId: string, final = true) {
  jest.useFakeTimers();
  const gateway = gatewayFor(machineId);
  let emit: ((event: StreamEvent) => void) | null = null;
  streamRouter.open = (_machine, _request, onEvent) => { emit = onEvent as (event: StreamEvent) => void; return Promise.resolve(1); };
  streamRouter.close = () => {};
  const pending: PromiseWithResolvers<MessageUsage[]>[] = [];
  gateway.call = ((request: GatewayRequest) => {
    if (request.op !== "usage.messages") throw new Error("Unexpected lookup");
    const reply = Promise.withResolvers<MessageUsage[]>();
    pending.push(reply);
    return reply.promise;
  }) as unknown as typeof gateway.call;
  const release = gateway.watch();
  await Promise.resolve();
  const live = (cents: number, updated_ms: number) => {
    const value: LiveUsage = { threads: [{ thread_id: "thread", totals: totals(cents) }], updated_ms };
    emit!({ kind: "items", items: [{ stream: "gateway", item: { kind: "live", value } }] });
  };
  // Count subscriptions: the footer's effect must subscribe once, not on every cache change.
  const track = gateway.track.bind(gateway);
  const subscriptions = { count: 0 };
  gateway.track = (threadId, responseId) => { subscriptions.count++; return track(threadId, responseId); };
  const footer = await footerHarness(gateway, "response", final);
  const settle = async () => { footer.flush(); jest.advanceTimersByTime(50); for (let i = 0; i < 4; i++) await Promise.resolve(); footer.flush(); };
  const row = (cents: number, completeness: "complete" | "partial" = "complete"): MessageUsage => ({ response_id: "response", model_label: "model", included: false, totals: totals(cents, completeness) });
  return { gateway, pending, release, live, footer, settle, row, subscriptions };
}

test("a message footer keeps its cost through live updates, never blanks while a refetch is pending or failed, and leaves the cache on unmount", async () => {
  const { gateway, pending, release, live, footer, settle, row } = await footerScenario("message-footer-cost");
  try {
    live(1, 1);
    await settle();
    // The ledger has the response but has not priced it yet: show nothing, not "—" or "$0.00".
    pending[0]!.resolve([row(0, "partial")]);
    await settle();
    expect(footer.rendered()).toBe("");
    live(2, 2);
    await settle();
    pending[1]!.resolve([row(20)]);
    await settle();
    expect(footer.rendered()).toBe("$0.20");
    // The turn keeps streaming: every request moves the thread's live totals while each refetch
    // is pending, fails or repeats the same value.
    const answers: ((reply: PromiseWithResolvers<MessageUsage[]>) => void)[] = [
      reply => reply.reject(new Error("Connection request limit")),
      reply => reply.resolve([row(20)]),
      reply => reply.reject(new Error("Connection request limit")),
      reply => reply.resolve([row(20)]),
    ];
    for (const [index, answer] of answers.entries()) {
      live(index + 3, index + 3);
      footer.flush();
      expect(footer.rendered()).toBe("$0.20");
      await settle();
      expect(footer.rendered()).toBe("$0.20");
      answer(pending.at(-1)!);
      await settle();
      expect(footer.rendered()).toBe("$0.20");
    }
    live(9, 9);
    await settle();
    pending.at(-1)!.resolve([row(60)]);
    await settle();
    expect(footer.rendered()).toBe("$0.60");
    expect(pending).toHaveLength(answers.length + 3);
    // Every value the footer ever rendered, in order: it appeared once, then changed once.
    expect(footer.log).toEqual(["", "$0.20", "$0.60"]);
    // A successful reply is authoritative: an unpriced row hides the cost rather than keeping it.
    live(10, 10);
    await settle();
    pending.at(-1)!.resolve([row(0, "partial")]);
    await settle();
    expect(footer.rendered()).toBe("");
  } finally {
    footer.dispose();
  }
  await settle();
  expect(gateway.messageUsage).toEqual({});
  release();
});

test("a footer mounted across the last watcher's release does not refill the cache, and refetches when a watcher returns", async () => {
  const { gateway, pending, release, live, footer, settle, row, subscriptions } = await footerScenario("message-footer-watcher");
  try {
    live(1, 1);
    await settle();
    pending[0]!.resolve([row(20)]);
    await settle();
    expect(footer.rendered()).toBe("$0.20");
    release();
    for (let i = 0; i < 3; i++) await settle();
    // Nothing refreshes usage without the stream, so the footer neither keeps nor refetches it.
    expect(gateway.messageUsage).toEqual({});
    expect(footer.rendered()).toBe("");
    expect(pending).toHaveLength(1);
    const again = gateway.watch();
    await settle();
    expect(pending).toHaveLength(2);
    pending[1]!.resolve([row(60)]);
    await settle();
    expect(footer.rendered()).toBe("$0.60");
    expect(subscriptions.count).toBe(1);
    again();
  } finally {
    footer.dispose();
  }
});

test("a correlated subscription footer shows inclusion and then a labelled API-equivalent estimate", async () => {
  const { pending, release, live, footer, settle, row } = await footerScenario("message-footer-included");
  try {
    live(1, 1);
    await settle();
    const included = row(0);
    included.included = true;
    included.totals.subscription_value_usd = { usd: null, quality: "unknown", completeness: "complete" };
    pending[0]!.resolve([included]);
    await settle();
    expect(footer.rendered()).toBe("Included");
    live(2, 2);
    await settle();
    pending[1]!.resolve([{ ...included, totals: { ...included.totals, subscription_value_usd: { usd: 0.42, quality: "estimated", completeness: "complete" } } }]);
    await settle();
    expect(footer.rendered()).toBe("Included (≈$0.42 API)");
    expect(footer.log).toEqual(["", "Included", "Included (≈$0.42 API)"]);
  } finally {
    footer.dispose();
    release();
  }
});

test("correlated partial prices show the known amount without a plus and say some costs aren't known", async () => {
  const { pending, release, live, footer, settle, row } = await footerScenario("message-footer-partial-price");
  try {
    live(1, 1);
    await settle();
    const partial = row(42);
    partial.included = true;
    partial.totals.subscription_value_usd = { usd: 0.42, quality: "partial", completeness: "complete" };
    pending[0]!.resolve([partial]);
    await settle();
    expect(footer.rendered()).toBe("Included (≈$0.42 API)");
    expect(footer.detail()).toContain("Some costs aren't known yet");
    expect(footer.spoken()).toBe("Included (≈$0.42 API). Some costs aren't known yet");
    live(2, 2);
    await settle();
    expect(footer.rendered()).toBe("Included (≈$0.42 API)");
    const api = row(58);
    api.totals.api_charges_usd.quality = "partial";
    pending[1]!.resolve([api]);
    await settle();
    expect(footer.rendered()).toBe("$0.58");
    expect(footer.detail()).toContain("Some costs aren't known yet");
    expect(footer.spoken()).toBe("$0.58. Some costs aren't known yet");
    expect(footer.log).toEqual(["", "Included (≈$0.42 API)", "$0.58"]);
    const whole = row(58);
    live(3, 3);
    await settle();
    pending[2]!.resolve([whole]);
    await settle();
    expect(footer.rendered()).toBe("$0.58");
    expect(footer.detail()).not.toContain("known yet");
    expect(footer.spoken()).toBe("$0.58");
  } finally {
    footer.dispose();
    release();
  }
});

test("intermediate prose shows and subscribes to no cost: only a final answer has a meta row", async () => {
  const { pending, release, live, footer, settle, subscriptions } = await footerScenario("message-footer-intermediate", false);
  try {
    live(1, 1);
    await settle();
    expect(subscriptions.count).toBe(0);
    expect(pending).toHaveLength(0);
    expect(footer.rendered()).toBe("");
  } finally {
    footer.dispose();
    release();
  }
});

// The production template, server-rendered with its own label tables and wording; components the
// rows under test don't reach are stubs, and the ones they do (Icon, StatusGlyph) are real. The
// template is compiled here at run time, so it is imported from a data URL, not statically.
const dataModule = (code: string) => `data:text/javascript;base64,${Buffer.from(code).toString("base64")}`;
const runtime = (path: string) => JSON.stringify(new URL(`../../../node_modules/svelte/src/${path}`, import.meta.url).href);
const serverCode = (source: string, filename: string) => compile(source, { filename, generate: "server", dev: false }).js.code
  .replace(/['"]svelte\/internal\/server['"]/g, runtime("internal/server/index.js"));
const iconUrl = dataModule(serverCode(await readFile(new URL("Icon.svelte", import.meta.url), "utf8"), "Icon.svelte")
  .replace(/['"]@melonsmasher\/noli-presentation\/brand['"]/g, JSON.stringify(import.meta.resolve("@melonsmasher/noli-presentation/brand"))));
const glyphUrl = dataModule(serverCode(await readFile(new URL("StatusGlyph.svelte", import.meta.url), "utf8"), "StatusGlyph.svelte").replace(/['"]\.\/Icon\.svelte['"]/g, JSON.stringify(iconUrl)));
const textStub = dataModule(serverCode("<script>let { source = '', error = '' } = $props();</script><span class=\"stub\">{source}{error}</span>", "TextStub.svelte"));
const emptyStub = dataModule(serverCode("<span></span>", "EmptyStub.svelte"));
const viewSource = await readFile(new URL("TimelineItemView.svelte", import.meta.url), "utf8");
const labels = viewSource.slice(viewSource.indexOf("  const PROMPT_STATE_LABEL:"), viewSource.indexOf("  // Disclosure state"));
const markup = viewSource.slice(viewSource.indexOf("</script>") + 9, viewSource.indexOf("<!-- svelte-ignore a11y_click_events_have_key_events"));
const timelineView = (await import(dataModule(serverCode(`<script lang="ts">
  import Icon from "./Icon.svelte";
  import StatusGlyph from "./StatusGlyph.svelte";
  import Markdown from "./TextStub.svelte";
  import ProviderError from "./TextStub.svelte";
  import Empty from "./EmptyStub.svelte";
  import { compactionLabel, deliveryLabel, interruptDetail, markerLabel, promptStatus, receiptStatus, longPrompt, type MessageAnnotation } from "@melonsmasher/noli-presentation/timeline";
  import type { PromptState } from "@melonsmasher/noli-contracts";
  const SubagentReport = Empty, InputCard = Empty, AttachmentCard = Empty, SelectionContext = Empty, TaskSnapshotDiff = Empty, TurnFiles = Empty;
  let { item, annotation = undefined, copyAnswer = null, cancellable = false, open = [] } = $props();
  const answerCopy = copyAnswer ? copyAnswer().trim() : "";
  const store = { canCancelPending: () => cancellable, cancelPending() {} };
  const clockTime = () => "12:00", imageUrl = () => "", onOpenBranch = () => {};
  const opened = (kind) => open.includes(kind), setOpen = () => {};
  const promptText = "", promptFolded = false, copyStatus = "idle", copy = () => {};
  let preview = null, assistantText;
  const messageUsage = null, messageCost = null, messageCostNote = null, messageCostDetail = "";
  const machineId = "machine", threadId = "thread", agentId = undefined, changedFiles = undefined;
${labels}
</script>${markup}`, "TimelineItemMarkup.svelte")
  .replace(/['"]\.\/Icon\.svelte['"]/g, JSON.stringify(iconUrl))
  .replace(/['"]\.\/StatusGlyph\.svelte['"]/g, JSON.stringify(glyphUrl))
  .replace(/['"]\.\/TextStub\.svelte['"]/g, JSON.stringify(textStub))
  .replace(/['"]\.\/EmptyStub\.svelte['"]/g, JSON.stringify(emptyStub))
  .replace(/['"]@melonsmasher\/noli-presentation\/timeline['"]/g, JSON.stringify(import.meta.resolve("@melonsmasher/noli-presentation/timeline")))))).default;
const html = (props: Record<string, unknown>) => render(timelineView, { props }).body;
const item = (body: unknown) => ({ id: "item", entry_id: "entry", binding_id: "b", on_path: true, created_ms: 1, body });
const prompt = (delivery: string, state = "sent") => item({ kind: "prompt", text: "Run it", delivery, state });
/** The bubble's own markup, from its opening tag to the meta row that follows it. */
const bubble = (page: string) => page.slice(page.search(/class="bubble[\s"]/), page.search(/class="message-meta[\s"]/));
/** What a reader sees: tags removed, spaces collapsed. */
const text = (page: string) => page.replace(/<[^>]+>/g, "").replace(/&nbsp;|\u00a0/g, " ").replace(/\s+/g, " ");

test("a steer or follow-up is named above its bubble with Noli's glyph; a prompt has no marker", () => {
  const steer = html({ item: prompt("steer") });
  expect(steer).toMatch(/class="delivery-marker[^"]*"[^>]*data-tooltip="Steered the agent while it worked"/);
  expect(text(steer)).toContain("Steer: Steered the agent while it worked");
  expect(steer.search(/class="delivery-marker/)).toBeLessThan(steer.search(/class="bubble[\s"]/));
  expect(text(html({ item: prompt("follow_up") }))).toContain("Follow-up: Queued as a follow-up");
  expect(html({ item: prompt("prompt") })).not.toContain("delivery-marker");
});

test("time, Copy and Branch sit below the bubble, outside it, and a sent message shows no status glyph", () => {
  for (const page of [html({ item: prompt("steer") }), html({ item: item({ kind: "user_message", text: "Run it" }) })]) {
    const meta = page.slice(page.search(/class="message-meta[\s"]/));
    expect(meta).toContain("12:00");
    expect(meta).toContain('aria-label="Copy full message"');
    expect(meta).toContain('aria-label="Open branch action"');
    expect(bubble(page)).not.toContain("Copy full message");
    expect(bubble(page)).not.toContain("12:00");
    expect(page).not.toMatch(/class="message-meta[^"]*attention/);
    expect(page).not.toContain("data-status=");
  }
  // Native messages share the prompt's bubble: no dashed "plain" variant.
  expect(html({ item: item({ kind: "user_message", text: "Run it" }) })).not.toMatch(/class="bubble plain/);
});

test("a status that needs the reader keeps the meta row shown; a delivered receipt only announces itself", () => {
  const pending = html({ item: prompt("prompt", "pending"), cancellable: true });
  expect(pending).toMatch(/class="message-meta[^"]*attention/);
  expect(pending).toContain('aria-label="Cancel pending message"');
  const receipt = (value: string) => html({ item: item({ kind: "user_message", text: "Run it" }), annotation: { kind: "communication", label: "To Reviewer", receipt: value } });
  const delivered = receipt("delivered");
  expect(delivered).toMatch(/role="status"[^>]*>Delivered</);
  expect(delivered).not.toContain("data-status=");
  const failed = receipt("failed");
  expect(failed).toMatch(/class="message-meta[^"]*attention/);
  expect(failed).toContain('data-status="failed"');
});

test("Copy and the time show on a final answer only", () => {
  const answer = item({ kind: "assistant", blocks: [{ type: "text", text: "Done." }], model: "anthropic/claude-sonnet-4", aborted: false, error: null });
  const final = html({ item: answer, copyAnswer: () => "Done." });
  expect(final).toContain('aria-label="Copy response"');
  expect(final).toMatch(/class="message-meta answer-meta[^"]*"/);
  expect(final).toContain("12:00");
  expect(final).toContain("anthropic/claude-sonnet-4");
  const intermediate = html({ item: answer });
  expect(intermediate).not.toContain("Copy response");
  expect(intermediate).not.toContain("message-meta");
  expect(intermediate).not.toContain("anthropic/claude-sonnet-4");
});

test("an image-only final answer keeps its time but has nothing to copy", () => {
  const image = item({ kind: "assistant", blocks: [{ type: "image", mime_type: "image/png", data: "AA==" }], model: null, aborted: false, error: null });
  const page = html({ item: image, copyAnswer: () => "" });
  expect(page).toMatch(/class="message-meta answer-meta[^"]*"/);
  expect(page).toContain("12:00");
  expect(page).not.toContain("Copy response");
});

test("compaction, interrupts and markers are sentence-case dividers; a compaction's summary is behind it", () => {
  const compaction = (open: string[]) => html({ item: item({ kind: "compaction", tokens_before: 182_000, summary: "Reviewed the flake" }), open });
  const closed = compaction([]);
  expect(closed).toContain("Context compacted from 182k tokens");
  expect(closed).toContain('aria-expanded="false"');
  expect(closed).not.toContain("Reviewed the flake");
  expect(compaction(["summary"])).toContain("Reviewed the flake");
  const stopped = text(html({ item: item({ kind: "turn_ended", end: "interrupted", error: "Interrupted by user", retryable: false }) }));
  expect(stopped).toContain("Run interrupted · You stopped the agent");
  // A recorded cause keeps its full diagnostic in a disclosure beside the divider, not only in a tooltip.
  const failed = html({ item: item({ kind: "turn_ended", end: "interrupted", error: "Tool budget exhausted\nat step 4", retryable: false }) });
  expect(text(failed)).toContain("Run interrupted · Tool budget exhausted");
  expect(failed).toContain("Tool budget exhausted\nat step 4</span>");
  expect(text(html({ item: item({ kind: "marker", text: "Model: anthropic/claude-sonnet-4" }) }))).toContain("Switched to anthropic/claude-sonnet-4");
});
