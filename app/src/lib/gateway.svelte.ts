import { untrack } from "svelte";
import { clientCall } from "./api";
import { streamRouter } from "./stream-router";
import type {
  AccountView, FleetGrantView, GatewayItem, GatewayRequest, GatewayResponse, LiveUsage, LoginView, MessageUsage, Money, PolicyView, PricingStatus, Tok, UsageTotals,
} from "@melonsmasher/noli-contracts";

type Op = GatewayRequest["op"];
export type GatewayResult<O extends Op> = Extract<GatewayResponse, { op: O }> extends { result: infer R } ? R : null;

function sameToken(a: Tok, b: Tok): boolean {
  return a.value === b.value && a.quality === b.quality && a.completeness === b.completeness;
}

function sameMoney(a: Money, b: Money): boolean {
  return a.usd === b.usd && a.quality === b.quality && a.completeness === b.completeness;
}

function sameTotals(a: UsageTotals, b: UsageTotals): boolean {
  return a.requests === b.requests && a.attempts === b.attempts && a.failures === b.failures
    && a.ttft_p50_ms === b.ttft_p50_ms && a.latency_p50_ms === b.latency_p50_ms
    && ((a.interval ?? null) === (b.interval ?? null) || a.interval != null && b.interval != null
      && a.interval.resolution === b.interval.resolution
      && a.interval.start_ms === b.interval.start_ms && a.interval.end_ms === b.interval.end_ms)
    && sameToken(a.input, b.input) && sameToken(a.output, b.output)
    && sameToken(a.cache_read, b.cache_read) && sameToken(a.cache_write, b.cache_write)
    && sameToken(a.reasoning, b.reasoning)
    && sameMoney(a.api_charges_usd, b.api_charges_usd)
    && sameMoney(a.subscription_value_usd, b.subscription_value_usd);
}

/** Latest Gateway state for one machine, fed by its `gateway` stream. */
export class MachineGateway {
  accounts = $state<AccountView[] | null>(null);
  policy = $state<PolicyView | null>(null);
  pricing = $state<PricingStatus | null>(null);
  fleet = $state<FleetGrantView[] | null>(null);
  live = $state<LiveUsage | null>(null);
  logins = $state<Record<string, LoginView>>({});
  error = $state("");
  #stream: number | null = null;
  #opening = false;
  // Every mounted view holds one reference; the stream stays open while any remain.
  #watchers = 0;
  // Per-message usage for mounted footers, keyed by thread then upstream response id; `null`
  // means the ledger had no row. Rows leave with their last subscriber, so the cache stays
  // as small as the mounted rows rather than growing with history.
  messageUsage = $state<Record<string, Record<string, MessageUsage | null>>>({});
  // Mounted footers per thread and response id, counted so a shared row leaves with the last one.
  #subscribers = new Map<string, Map<string, number>>();
  #wanted = new Map<string, Set<string>>();
  #flush: ReturnType<typeof setTimeout> | null = null;
  #fetching = false;
  // Bumped when the last watcher releases; a flight from an earlier watcher lifetime neither
  // deduplicates new lookups nor publishes its reply.
  #generation = 0;
  #inflight: { threadId: string; ids: Set<string>; dirty: boolean; generation: number } | null = null;

  constructor(readonly machineId: string) {}

  async call<R extends GatewayRequest>(request: R): Promise<GatewayResult<R["op"]>> {
    const response = (await clientCall(this.machineId, { command: "gateway", request })).result;
    if (response.op !== request.op) throw new Error("The machine returned an unexpected Gateway result.");
    return ("result" in response ? response.result : null) as GatewayResult<R["op"]>;
  }

  /** Hold the Gateway stream open; call the returned function exactly once to release. */
  watch(): () => void {
    if (this.#watchers++ === 0) {
      // A cache emptied by the last release refills for footers that are still mounted.
      for (const [threadId, ids] of this.#subscribers) for (const id of ids.keys()) this.#want(threadId, id);
    }
    if (this.#stream === null && !this.#opening) void this.#open();
    let released = false;
    return () => {
      if (released) return;
      released = true;
      if (--this.#watchers === 0) this.#close();
    };
  }

  #close() {
    if (this.#stream !== null) streamRouter.close(this.machineId, this.#stream);
    this.#stream = null;
    // Without the stream nothing would refresh cached usage, so none is kept.
    this.#wanted.clear();
    this.#generation++;
    if (Object.keys(this.messageUsage).length) this.messageUsage = {};
  }

  async #open() {
    this.#opening = true;
    const stream = await streamRouter.open(this.machineId, { stream: "gateway" }, event => {
      if (event.kind === "items") {
        for (const item of event.items) if (item.stream === "gateway") this.#apply(item.item);
      } else if (event.kind === "ended") {
        this.#stream = null;
        if (event.end.reason === "failed") this.error = event.end.error.message;
      }
    }, error => { this.error = error instanceof Error ? error.message : String(error); });
    this.#opening = false;
    // Every watcher may have released while the open was pending.
    if (stream !== null && this.#watchers === 0) streamRouter.close(this.machineId, stream);
    else this.#stream = stream;
  }

  #apply(item: GatewayItem) {
    this.error = "";
    switch (item.kind) {
      case "accounts": this.accounts = item.value; break;
      case "policy": this.policy = item.value; break;
      case "pricing": this.pricing = item.value; break;
      case "fleet": this.fleet = item.value; break;
      case "live": {
        const previous = new Map(this.live?.threads.map(thread => [thread.thread_id, thread.totals]));
        const changed = new Set<string>();
        for (const thread of item.value.threads) {
          const totals = previous.get(thread.thread_id);
          if (!totals || !sameTotals(totals, thread.totals)) changed.add(thread.thread_id);
          previous.delete(thread.thread_id);
        }
        // Threads absent from the new snapshot are refetched too; the ledger still has their rows.
        for (const id of previous.keys()) changed.add(id);
        if (this.#inflight && changed.has(this.#inflight.threadId)) this.#inflight.dirty = true;
        // Only mounted footers refetch. Their rows keep rendering until the reply lands.
        for (const id of changed) for (const responseId of this.#subscribers.get(id)?.keys() ?? []) this.#want(id, responseId);
        this.live = item.value;
        break;
      }
      case "login": this.logins = { ...this.logins, [item.value.login_id]: item.value }; break;
    }
  }

  /** Cached usage for one assistant message. Reading never fetches; `track` does. */
  message(threadId: string, responseId: string): MessageUsage | undefined {
    return this.messageUsage[threadId]?.[responseId] ?? undefined;
  }

  /**
   * Keep one message's usage loaded while a footer shows it; call the returned function exactly
   * once on unmount. The row is fetched once, refetched when its thread's live totals change,
   * and dropped when its last subscriber leaves.
   */
  track(threadId: string, responseId: string): () => void {
    let ids = this.#subscribers.get(threadId);
    if (!ids) this.#subscribers.set(threadId, ids = new Map());
    const count = ids.get(responseId) ?? 0;
    ids.set(responseId, count + 1);
    // `null` records a missing ledger row; retry only after this thread's live totals change.
    // Untracked: a caller's effect must not re-run (and resubscribe) whenever the cache changes.
    const cached = untrack(() => this.messageUsage[threadId]);
    if (!count && !(cached && responseId in cached)) this.#want(threadId, responseId);
    let released = false;
    return () => {
      if (released) return;
      released = true;
      const left = ids.get(responseId)! - 1;
      if (left) { ids.set(responseId, left); return; }
      ids.delete(responseId);
      if (!ids.size) this.#subscribers.delete(threadId);
      // A row remounted in the same update (windowing, regrouping) keeps its cached usage.
      queueMicrotask(() => this.#evict(threadId, responseId));
    };
  }

  #subscribed(threadId: string, responseId: string): boolean {
    return this.#subscribers.get(threadId)?.has(responseId) ?? false;
  }

  #evict(threadId: string, responseId: string) {
    if (this.#subscribed(threadId, responseId)) return;
    const wanted = this.#wanted.get(threadId);
    wanted?.delete(responseId);
    if (wanted?.size === 0) this.#wanted.delete(threadId);
    const cached = this.messageUsage[threadId];
    if (!cached || !(responseId in cached)) return;
    const rest = { ...cached };
    delete rest[responseId];
    const next = { ...this.messageUsage };
    if (Object.keys(rest).length) next[threadId] = rest;
    else delete next[threadId];
    this.messageUsage = next;
  }

  #want(threadId: string, responseId: string) {
    // Without a watcher nothing keeps rows fresh; subscriptions are fetched when one arrives.
    if (!this.#watchers) return;
    const flight = this.#inflight;
    if (flight?.generation === this.#generation && flight.threadId === threadId && flight.ids.has(responseId)) return;
    let ids = this.#wanted.get(threadId);
    if (!ids) this.#wanted.set(threadId, ids = new Set());
    if (ids.has(responseId)) return;
    ids.add(responseId);
    if (!this.#fetching) this.#flush ??= setTimeout(() => void this.#fetch(), 50);
  }

  async #fetch() {
    this.#flush = null;
    this.#fetching = true;
    try {
      while (this.#wanted.size) {
        const [threadId, ids] = this.#wanted.entries().next().value!;
        this.#wanted.delete(threadId);
        const flight = { threadId, ids, dirty: false, generation: this.#generation };
        this.#inflight = flight;
        let rows: MessageUsage[] | null = null;
        try {
          rows = await this.call({ op: "usage.messages", thread_id: threadId, response_ids: [...ids] });
        } catch {
          // A transport failure is not an answer; `rows` stays null.
        }
        this.#inflight = null;
        if (flight.generation !== this.#generation) continue;
        if (flight.dirty) {
          // A live update overtook this read. Coalesce its mounted IDs into one fresh follow-up.
          for (const id of ids) if (this.#subscribed(threadId, id)) this.#want(threadId, id);
          continue;
        }
        const found = new Map(rows?.map(row => [row.response_id, row]));
        const previous = this.messageUsage[threadId];
        let next: Record<string, MessageUsage | null> | null = null;
        for (const id of ids) {
          if (!this.#subscribed(threadId, id)) continue;
          const cached = previous !== undefined && id in previous;
          const old = previous?.[id] ?? null;
          let value: MessageUsage | null;
          if (rows === null) {
            // A failed read keeps the last known row, and records a first miss so re-renders
            // stay quiet until this thread's live totals change.
            if (cached) continue;
            value = null;
          } else {
            // A reply is authoritative: a priced, unpriced or omitted (removed) row replaces the
            // cache. An identical row keeps its object so the footer does not re-render.
            const row = found.get(id) ?? null;
            if (cached && (row === old || row && old && old.model_label === row.model_label && old.included === row.included && sameTotals(old.totals, row.totals))) continue;
            value = row;
          }
          next ??= { ...previous };
          next[id] = value;
        }
        if (next) this.messageUsage = { ...this.messageUsage, [threadId]: next };
      }
    } finally {
      this.#inflight = null;
      this.#fetching = false;
    }
  }
}

const machines = new Map<string, MachineGateway>();

/** One shared Gateway view per machine so every surface reads the same live state. */
export function gatewayFor(machineId: string): MachineGateway {
  let gateway = machines.get(machineId);
  if (!gateway) machines.set(machineId, gateway = new MachineGateway(machineId));
  return gateway;
}
