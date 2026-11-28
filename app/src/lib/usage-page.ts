import type { Money, Tok, UsageOverview, UsagePoint, UsageQuery, UsageRow } from "@melonsmasher/noli-contracts";
import { addMoney, addTokens, totalTokens } from "@melonsmasher/noli-presentation/metrics";

/** Everything one Metrics selection shows, as answered by its machine. */
export interface UsagePage {
  overview: UsageOverview;
  series: UsagePoint[];
  rows: UsageRow[];
  fleetRows: UsageRow[];
  query: UsageQuery;
}

/** Fleet totals retain both provenance and finality; plotting zeros are not evidence. */
export function fleetUsage(rows: readonly UsageRow[]): { api: Money; plan: Money; tokens: Tok; requests: number } {
  let api: Money = { usd: null, quality: "unknown", completeness: "unknown" };
  let plan: Money = { ...api };
  let tokens: Tok = { value: null, quality: "unknown", completeness: "unknown" };
  let requests = 0;
  let first = true;
  for (const row of rows) {
    const next = totalTokens(row.totals);
    api = first ? row.totals.api_charges_usd : addMoney(api, row.totals.api_charges_usd);
    plan = first ? row.totals.subscription_value_usd : addMoney(plan, row.totals.subscription_value_usd);
    tokens = first ? next : addTokens(tokens, next);
    requests += row.totals.requests;
    first = false;
  }
  return { api, plan, tokens, requests };
}

type Parts = Omit<UsagePage, "query">;
export type UsageOutcome<T> = { ok: true; value: T } | { ok: false; error: unknown };

// Recently answered selections, newest last. A reopened page shows its last
// answer at once and refreshes it in place (#286).
const LIMIT = 32;
const pages = new Map<string, UsagePage>();

export function cachedUsage(key: string): UsagePage | undefined {
  return pages.get(key);
}

export function rememberUsage(key: string, page: UsagePage): void {
  pages.delete(key);
  pages.set(key, page);
  for (const oldest of pages.keys()) {
    if (pages.size <= LIMIT) break;
    pages.delete(oldest);
  }
}

/** Test seam: forget every remembered page. */
export function forgetUsage(): void {
  pages.clear();
}

/**
 * Awaits the page's requests together and hands each outcome to `publish` as
 * it lands, so every section fills in independently instead of waiting for
 * the slowest request or failing with another. Resolves with every part when
 * all succeeded (a page worth remembering), otherwise with null.
 */
export async function fillUsage(
  requests: { [K in keyof Parts]: Promise<Parts[K]> },
  publish: <K extends keyof Parts>(part: K, outcome: UsageOutcome<Parts[K]>) => void,
): Promise<Parts | null> {
  let complete = true;
  const land = <K extends keyof Parts>(part: K) => requests[part].then(
    value => { publish(part, { ok: true, value }); return value; },
    (error: unknown) => { complete = false; publish(part, { ok: false, error }); return undefined; },
  );
  const [overview, series, rows, fleetRows] = await Promise.all([land("overview"), land("series"), land("rows"), land("fleetRows")]);
  return complete ? { overview: overview!, series: series!, rows: rows!, fleetRows: fleetRows! } : null;
}
