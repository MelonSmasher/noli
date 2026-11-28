import { afterEach, beforeEach, expect, jest, test } from "bun:test";
import type { GatewayRequest, LiveUsage, MessageUsage, StreamEvent } from "@melonsmasher/noli-contracts";
import { gatewayFor, type MachineGateway } from "./gateway.svelte";
import { streamRouter } from "./stream-router";

const real = { open: streamRouter.open, close: streamRouter.close };
let opens: PromiseWithResolvers<number>[] = [];
let closed: number[] = [];
let handler: ((event: StreamEvent) => void) | null = null;

function totals(value: number): LiveUsage["threads"][number]["totals"] {
  const token = { value, quality: "reported" as const, completeness: "complete" as const };
  const money = { usd: value / 100, quality: "reported" as const, completeness: "complete" as const };
  return {
    interval: null, requests: value, attempts: value, failures: 0,
    input: { ...token }, output: { ...token }, cache_read: { ...token }, cache_write: { ...token }, reasoning: { ...token },
    api_charges_usd: { ...money }, subscription_value_usd: { ...money }, ttft_p50_ms: null, latency_p50_ms: null,
  };
}

function tick(threads: Record<string, number>, updated_ms = 1) {
  const value: LiveUsage = { threads: Object.entries(threads).map(([thread_id, value]) => ({ thread_id, totals: totals(value) })), updated_ms };
  handler!({ kind: "items", items: [{ stream: "gateway", item: { kind: "live", value } }] });
}

function messageUsage(response_id: string, value: number): MessageUsage {
  return { response_id, model_label: "model", included: false, totals: totals(value) };
}

beforeEach(() => {
  opens = [];
  closed = [];
  streamRouter.open = (_machine, _request, onEvent) => {
    handler = onEvent as (event: StreamEvent) => void;
    const open = Promise.withResolvers<number>();
    opens.push(open);
    return open.promise;
  };
  streamRouter.close = (_machine, id) => { closed.push(id); };
});
afterEach(() => { Object.assign(streamRouter, real); jest.useRealTimers(); });

test("a shared Gateway stream stays open until its last watcher releases", async () => {
  const gateway = gatewayFor("two-watchers");
  const bottomBar = gateway.watch();
  const settings = gateway.watch();
  expect(opens).toHaveLength(1);
  opens[0]!.resolve(7);
  await opens[0]!.promise;
  settings();
  settings();
  expect(closed).toEqual([]);
  bottomBar();
  expect(closed).toEqual([7]);
});

test("a stream whose watchers all released while it was opening is closed when it opens", async () => {
  const gateway = gatewayFor("released-while-opening");
  gateway.watch()();
  expect(closed).toEqual([]);
  opens[0]!.resolve(9);
  await opens[0]!.promise;
  await Promise.resolve();
  expect(closed).toEqual([9]);
  // A later watcher opens a fresh stream rather than reusing the closed one.
  gateway.watch();
  expect(opens).toHaveLength(2);
});

test("a message with no ledger row is looked up once, then again only after its thread's live usage changes", async () => {
  jest.useFakeTimers();
  const gateway = gatewayFor("message-usage");
  const lookups: string[][] = [];
  gateway.call = (async (request: GatewayRequest) => {
    if (request.op === "usage.messages") lookups.push(request.response_ids);
    return [];
  }) as unknown as typeof gateway.call;
  const settle = async () => { jest.advanceTimersByTime(50); for (let i = 0; i < 3; i++) await Promise.resolve(); };
  gateway.watch();
  gateway.track("thread", "resp_1");
  expect(gateway.message("thread", "resp_1")).toBeUndefined();
  await settle();
  for (let i = 0; i < 5; i++) expect(gateway.message("thread", "resp_1")).toBeUndefined();
  // A second footer for the same response shares the cached miss.
  gateway.track("thread", "resp_1");
  await settle();
  expect(lookups).toEqual([["resp_1"]]);
  // Usage for another thread leaves this miss cached; usage for this thread retries it.
  tick({ other: 1 });
  await settle();
  expect(lookups).toHaveLength(1);
  tick({ thread: 1 });
  await settle();
  expect(lookups).toEqual([["resp_1"], ["resp_1"]]);
  jest.useRealTimers();
});

function usageLookup(machineId: string) {
  const gateway = gatewayFor(machineId);
  const pending: { request: Extract<GatewayRequest, { op: "usage.messages" }>; reply: PromiseWithResolvers<MessageUsage[]> }[] = [];
  gateway.call = ((request: GatewayRequest) => {
    if (request.op !== "usage.messages") throw new Error("Unexpected lookup");
    const reply = Promise.withResolvers<MessageUsage[]>();
    pending.push({ request, reply });
    return reply.promise;
  }) as unknown as typeof gateway.call;
  const settle = async () => { jest.advanceTimersByTime(50); for (let i = 0; i < 4; i++) await Promise.resolve(); };
  return { gateway, pending, settle, tick };
}

function cachedRows(gateway: MachineGateway) {
  return Object.values(gateway.messageUsage).reduce((sum, thread) => sum + Object.keys(thread).length, 0);
}

test("pending message lookups deduplicate re-renders and serialize new messages across threads", async () => {
  jest.useFakeTimers();
  const { gateway, pending, settle } = usageLookup("bounded-message-usage");
  gateway.watch();
  gateway.track("thread", "response");
  await settle();
  gateway.track("thread", "next");
  gateway.track("other", "other-response");
  for (let i = 0; i < 65; i++) {
    gateway.message("thread", "response");
    gateway.message("thread", "next");
    gateway.message("other", "other-response");
    await settle();
  }
  expect(pending.map(p => p.request.response_ids)).toEqual([["response"]]);
  pending[0]!.reply.resolve([]);
  await settle();
  expect(pending[1]!.request).toMatchObject({ thread_id: "thread", response_ids: ["next"] });
  expect(pending).toHaveLength(2);
  pending[1]!.reply.resolve([]);
  await settle();
  expect(pending[2]!.request).toMatchObject({ thread_id: "other", response_ids: ["other-response"] });
  pending[2]!.reply.resolve([]);
  await settle();
  gateway.message("thread", "response");
  gateway.message("thread", "next");
  gateway.message("other", "other-response");
  await settle();
  expect(pending).toHaveLength(3);
});

test("live updates during a pending lookup coalesce into one fresh read without publishing the old result", async () => {
  jest.useFakeTimers();
  const { gateway, pending, settle, tick } = usageLookup("invalidated-message-usage");
  gateway.watch();
  gateway.track("thread", "response");
  await settle();
  for (let i = 0; i < 10; i++) {
    tick({ thread: i + 1 });
    await settle();
  }
  expect(pending).toHaveLength(1);
  const stale = messageUsage("response", 10);
  const fresh = messageUsage("response", 20);
  pending[0]!.reply.resolve([stale]);
  await settle();
  expect(gateway.message("thread", "response")).toBeUndefined();
  expect(pending).toHaveLength(2);
  tick({ thread: 10, other: 1 });
  pending[1]!.reply.resolve([fresh]);
  await settle();
  expect(gateway.message("thread", "response")).toEqual(fresh);
  await settle();
  expect(pending).toHaveLength(2);
});

test("a failed message lookup stays quiet across re-renders and recovers on the next live update", async () => {
  jest.useFakeTimers();
  const { gateway, pending, settle, tick } = usageLookup("failed-message-usage");
  gateway.watch();
  gateway.track("thread", "response");
  await settle();
  pending[0]!.reply.reject(new Error("Connection request limit"));
  await settle();
  for (let i = 0; i < 10; i++) {
    gateway.message("thread", "response");
    await settle();
  }
  expect(pending).toHaveLength(1);
  tick({ thread: 1 });
  await settle();
  const recovered = messageUsage("response", 7);
  pending[1]!.reply.resolve([recovered]);
  await settle();
  expect(gateway.message("thread", "response")).toEqual(recovered);
});

test("unchanged live totals retain cached rows and misses for multiple threads", async () => {
  jest.useFakeTimers();
  const { gateway, pending, settle, tick } = usageLookup("unchanged-live-message-usage");
  gateway.watch();
  tick({ first: 1, second: 2 });
  const row = messageUsage("response", 1);
  gateway.messageUsage = { first: { response: row }, second: { missing: null } };
  gateway.track("first", "response");
  gateway.track("second", "missing");
  const cache = gateway.messageUsage;
  for (let i = 0; i < 5; i++) {
    tick({ second: 2, first: 1 }, i + 2);
    expect(gateway.message("first", "response")).toEqual(row);
    expect(gateway.message("second", "missing")).toBeUndefined();
    await settle();
  }
  expect(gateway.messageUsage).toBe(cache);
  expect(pending).toHaveLength(0);
  expect(gateway.live?.updated_ms).toBe(6);
});

test("a live update refetches only the mounted rows of the thread whose totals changed and keeps them visible meanwhile", async () => {
  jest.useFakeTimers();
  const { gateway, pending, settle, tick } = usageLookup("selective-live-message-usage");
  gateway.watch();
  tick({ first: 1, second: 2, third: 3 });
  const row = messageUsage("response", 1);
  gateway.messageUsage = { first: { response: row }, second: { response: row }, third: { missing: null } };
  for (const thread of ["first", "second"]) gateway.track(thread, "response");
  gateway.track("third", "missing");
  tick({ first: 1, second: 4, third: 3 });
  const firstShown = gateway.message("first", "response"), secondShown = gateway.message("second", "response");
  expect(firstShown).toEqual(row);
  expect(secondShown).toEqual(row);
  expect(gateway.message("third", "missing")).toBeUndefined();
  await settle();
  expect(pending.map(p => p.request)).toEqual([{ op: "usage.messages", thread_id: "second", response_ids: ["response"] }]);
  const fresh = messageUsage("response", 4);
  pending[0]!.reply.resolve([fresh]);
  await settle();
  expect(gateway.message("second", "response")).toEqual(fresh);
  expect(gateway.message("first", "response")).toBe(firstShown);
  await settle();
  expect(pending).toHaveLength(1);
});

test("a thread removed from live usage keeps its rows while one refetch confirms them", async () => {
  jest.useFakeTimers();
  const { gateway, pending, settle, tick } = usageLookup("removed-live-message-usage");
  gateway.watch();
  tick({ removed: 1, retained: 2 });
  const row = messageUsage("response", 1);
  gateway.messageUsage = { removed: { response: row }, retained: { response: row } };
  for (const thread of ["removed", "retained"]) gateway.track(thread, "response");
  const cache = gateway.messageUsage;
  tick({ retained: 2 });
  const shown = gateway.message("removed", "response");
  expect(shown).toEqual(row);
  expect(gateway.message("retained", "response")).toEqual(row);
  await settle();
  expect(pending.map(p => p.request.thread_id)).toEqual(["removed"]);
  pending[0]!.reply.resolve([messageUsage("response", 1)]);
  await settle();
  // An identical answer keeps the cached objects, so no row re-renders.
  expect(gateway.messageUsage).toBe(cache);
  expect(gateway.message("removed", "response")).toBe(shown);
  await settle();
  expect(pending).toHaveLength(1);
});

async function pricedRow(machineId: string) {
  const lookup = usageLookup(machineId);
  lookup.gateway.watch();
  lookup.tick({ thread: 1 });
  const unmount = lookup.gateway.track("thread", "response");
  await lookup.settle();
  lookup.pending[0]!.reply.resolve([messageUsage("response", 10)]);
  await lookup.settle();
  expect(lookup.gateway.message("thread", "response")).toEqual(messageUsage("response", 10));
  return { ...lookup, unmount };
}

test("while a refetch is pending or has failed, a mounted row keeps its last known usage", async () => {
  jest.useFakeTimers();
  const { gateway, pending, settle, tick } = await pricedRow("pending-failed-message-usage");
  const shown = gateway.message("thread", "response");
  // Each request the streaming turn makes changes the thread's live totals.
  tick({ thread: 2 }, 2);
  expect(gateway.message("thread", "response")).toBe(shown);
  await settle();
  expect(pending).toHaveLength(2);
  expect(gateway.message("thread", "response")).toBe(shown);
  pending[1]!.reply.reject(new Error("Connection request limit"));
  await settle();
  expect(gateway.message("thread", "response")).toBe(shown);
  tick({ thread: 3 }, 3);
  await settle();
  const fresh = messageUsage("response", 30);
  pending[2]!.reply.resolve([fresh]);
  await settle();
  expect(gateway.message("thread", "response")).toEqual(fresh);
  expect(pending).toHaveLength(3);
});

test("a successful reply with an unpriced row replaces the cached priced row", async () => {
  jest.useFakeTimers();
  const { gateway, pending, settle, tick } = await pricedRow("unpriced-message-usage");
  const priced = messageUsage("response", 10);
  const unpriced: MessageUsage = { ...priced, totals: { ...priced.totals, api_charges_usd: { usd: null, quality: "unknown", completeness: "unknown" }, subscription_value_usd: { usd: null, quality: "unknown", completeness: "unknown" } } };
  tick({ thread: 2 }, 2);
  await settle();
  pending[1]!.reply.resolve([unpriced]);
  await settle();
  expect(gateway.message("thread", "response")).toEqual(unpriced);
});

test("billing provenance updates even when message amounts are unchanged", async () => {
  jest.useFakeTimers();
  const { gateway, pending, settle, tick } = await pricedRow("included-message-usage");
  const included: MessageUsage = { ...messageUsage("response", 10), included: true };
  tick({ thread: 2 }, 2);
  await settle();
  pending[1]!.reply.resolve([included]);
  await settle();
  expect(gateway.message("thread", "response")).toEqual(included);
});

test("a successful reply that omits a cached row clears it", async () => {
  jest.useFakeTimers();
  const { gateway, pending, settle, tick } = await pricedRow("removed-row-message-usage");
  tick({ thread: 2 }, 2);
  await settle();
  pending[1]!.reply.resolve([]);
  await settle();
  expect(gateway.message("thread", "response")).toBeUndefined();
  expect(gateway.messageUsage.thread).toEqual({ response: null });
  // The miss is cached: re-renders stay quiet until the thread changes again.
  await settle();
  expect(pending).toHaveLength(2);
});

test("unchanged live usage during a pending lookup publishes its result without another read", async () => {
  jest.useFakeTimers();
  const { gateway, pending, settle, tick } = usageLookup("unchanged-pending-message-usage");
  gateway.watch();
  tick({ thread: 1, other: 2 });
  gateway.track("thread", "response");
  await settle();
  for (let i = 0; i < 5; i++) {
    tick({ thread: 1, other: 2 }, i + 2);
    await settle();
  }
  tick({ thread: 1, other: 3 }, 7);
  expect(pending).toHaveLength(1);
  const row = messageUsage("response", 1);
  pending[0]!.reply.resolve([row]);
  await settle();
  expect(gateway.message("thread", "response")).toEqual(row);
  await settle();
  expect(pending).toHaveLength(1);
});

test("removing a thread during its pending lookup discards the stale result and serializes a fresh read", async () => {
  jest.useFakeTimers();
  const { gateway, pending, settle, tick } = usageLookup("removed-pending-message-usage");
  gateway.watch();
  tick({ thread: 1, other: 2 });
  gateway.track("thread", "response");
  await settle();
  tick({ other: 2 });
  await settle();
  expect(pending).toHaveLength(1);
  pending[0]!.reply.resolve([messageUsage("response", 1)]);
  await settle();
  expect(gateway.message("thread", "response")).toBeUndefined();
  expect(pending).toHaveLength(2);
  expect(pending[1]!.request).toMatchObject({ thread_id: "thread", response_ids: ["response"] });
  const fresh = messageUsage("response", 2);
  pending[1]!.reply.resolve([fresh]);
  await settle();
  expect(gateway.message("thread", "response")).toEqual(fresh);
  expect(pending).toHaveLength(2);
});

test("a row leaves the cache with its last subscriber, but survives a remount in the same update", async () => {
  jest.useFakeTimers();
  const { gateway, pending, settle, tick, unmount } = await pricedRow("evicted-message-usage");
  // A second footer shares the row; the first leaving keeps it.
  const second = gateway.track("thread", "response");
  unmount();
  await settle();
  expect(gateway.message("thread", "response")).toBeDefined();
  // Windowing unmounts and remounts the row within one update: no refetch, no blank.
  second();
  const remounted = gateway.track("thread", "response");
  await settle();
  expect(gateway.message("thread", "response")).toBeDefined();
  expect(pending).toHaveLength(1);
  remounted();
  await settle();
  expect(gateway.message("thread", "response")).toBeUndefined();
  expect(gateway.messageUsage).toEqual({});
  // An unmounted row is not refetched by later live usage.
  tick({ thread: 9 }, 9);
  await settle();
  expect(pending).toHaveLength(1);
});

test("cached usage stays bounded by the mounted rows and empties when the last watcher releases", async () => {
  jest.useFakeTimers();
  const { gateway, pending, settle, tick } = usageLookup("bounded-retention-message-usage");
  const release = gateway.watch();
  const mounted = 5;
  const releases: (() => void)[] = [];
  let answered = 0, widest = 0, largest = 0;
  for (let i = 0; i < 40; i++) {
    // Each update touches one new response; only the last `mounted` footers stay mounted.
    releases.push(gateway.track("thread", `response-${i}`));
    if (i >= mounted) releases[i - mounted]!();
    tick({ thread: i + 1 }, i + 1);
    await settle();
    while (answered < pending.length) {
      const { request, reply } = pending[answered++]!;
      widest = Math.max(widest, request.response_ids.length);
      reply.resolve(request.response_ids.map(id => messageUsage(id, i + 1)));
      await settle();
    }
    largest = Math.max(largest, cachedRows(gateway));
  }
  expect(largest).toBeLessThanOrEqual(mounted + 1);
  expect(cachedRows(gateway)).toBe(mounted);
  // A live update refetches only mounted rows, never the whole history.
  expect(widest).toBeLessThanOrEqual(mounted);
  release();
  expect(gateway.messageUsage).toEqual({});
  // Footers still mounted refill once the stream is watched again.
  gateway.watch();
  await settle();
  expect(pending.at(-1)!.request.response_ids).toHaveLength(mounted);
});

test("a lookup still pending when the last watcher releases is discarded, and a reopened watcher fetches afresh", async () => {
  jest.useFakeTimers();
  const { gateway, pending, settle } = usageLookup("reopened-message-usage");
  const release = gateway.watch();
  gateway.track("thread", "response");
  await settle();
  expect(pending).toHaveLength(1);
  // The old reply is held across close and reopen.
  release();
  const again = gateway.watch();
  await settle();
  pending[0]!.reply.resolve([messageUsage("response", 1)]);
  await settle();
  expect(gateway.message("thread", "response")).toBeUndefined();
  expect(pending).toHaveLength(2);
  expect(pending[1]!.request).toMatchObject({ thread_id: "thread", response_ids: ["response"] });
  const fresh = messageUsage("response", 2);
  pending[1]!.reply.resolve([fresh]);
  await settle();
  expect(gateway.message("thread", "response")).toEqual(fresh);
  expect(pending).toHaveLength(2);
  again();
});

test("with no watcher a footer subscribes without fetching, and the first watcher fetches it", async () => {
  jest.useFakeTimers();
  const { gateway, pending, settle } = usageLookup("unwatched-message-usage");
  const unmount = gateway.track("thread", "response");
  for (let i = 0; i < 3; i++) await settle();
  expect(pending).toHaveLength(0);
  const release = gateway.watch();
  await settle();
  expect(pending.map(p => p.request.response_ids)).toEqual([["response"]]);
  pending[0]!.reply.resolve([messageUsage("response", 3)]);
  await settle();
  expect(gateway.message("thread", "response")).toEqual(messageUsage("response", 3));
  unmount();
  release();
});
