/**
 * Picks the account a turn runs on when its selection names "any account" for a harness. A port of
 * Noli's `router/modes.rs` and the affinity rule in `router/engine.rs`: drop the accounts that
 * cannot serve, let subscriptions lead with API keys as failover, keep the thread's last account
 * while it leads, and otherwise follow the schedule. Pure apart from the schedule's running scores.
 */
import {
  type AccountId,
  type AccountRecord,
  type AccountRouteReason,
  type AccountRouteSkipReason,
  type AccountSchedule,
  accountDriverKind,
  accountInstanceId,
  isApiKeyAccountKind,
  isProviderAvailable,
  type ProviderDriverKind,
  type ProviderInstanceId,
  type ServerProvider,
} from "@noli/contracts";
import { exhaustedUsageWindow } from "@noli/shared/usageLimits";

export interface AccountRouteInput {
  readonly driver: ProviderDriverKind;
  readonly model: string;
  readonly accounts: ReadonlyArray<AccountRecord>;
  readonly providers: ReadonlyArray<ServerProvider>;
  readonly schedule: AccountSchedule;
  readonly apiKeyFallback: boolean;
  /** The account instance the thread last ran on; it keeps the turn while it leads. */
  readonly lastInstanceId?: ProviderInstanceId | undefined;
  readonly now: number;
  /** When the account can serve the model again, or undefined when it can now. */
  readonly coolingUntil: (accountId: AccountId, model: string) => number | undefined;
  /** A project can switch an instance off. */
  readonly instanceEnabled: (instanceId: ProviderInstanceId) => boolean;
}

export interface AccountRouteDecision {
  readonly accountId: AccountId;
  readonly instanceId: ProviderInstanceId;
  readonly reason: AccountRouteReason;
  readonly skipped: ReadonlyArray<{
    readonly accountId: AccountId;
    readonly reason: AccountRouteSkipReason;
  }>;
}

/** Smooth weighted round-robin credit per pool and account, kept across turns. */
export type ScheduleScores = Map<string, Map<AccountId, number>>;

interface Candidate {
  readonly account: AccountRecord;
  readonly instanceId: ProviderInstanceId;
  readonly subscription: boolean;
  /** Share of the tightest applicable window left, 0 to 1. */
  readonly headroom: number;
  /** Earliest future reset of a subscription window that still has room. */
  readonly expiresMs: number | undefined;
}

const candidateOf = (
  account: AccountRecord,
  provider: ServerProvider,
  model: string,
  now: number,
): Candidate => {
  const subscription = !isApiKeyAccountKind(account.kind);
  const windows = (provider.usageLimits?.windows ?? []).filter(
    (window) => window.modelIds === undefined || window.modelIds.includes(model),
  );
  const resets = windows.flatMap((window) => {
    const resetMs = window.resetsAt === undefined ? Number.NaN : Date.parse(window.resetsAt);
    return window.usedPercent < 100 && Number.isFinite(resetMs) && resetMs > now ? [resetMs] : [];
  });
  return {
    account,
    instanceId: accountInstanceId(account.id),
    subscription,
    headroom: subscription
      ? Math.min(1, ...windows.map((window) => Math.max(0, 100 - window.usedPercent) / 100))
      : 1,
    expiresMs: subscription && resets.length > 0 ? Math.min(...resets) : undefined,
  };
};

const withinTier = (schedule: AccountSchedule, candidate: Candidate) =>
  schedule === "your_order" || schedule === "one_at_a_time" ? candidate.account.order : 0;

/**
 * Within one tier: "One at a time" drains the first account in order, "Your order" rotates among
 * the accounts that share the lowest order by weight, "Balanced" spreads by weight times headroom,
 * and "Expiring soonest" spends the allowance that resets first.
 */
const chooseBySchedule = (
  schedule: AccountSchedule,
  pool: string,
  candidates: ReadonlyArray<Candidate>,
  scores: ScheduleScores,
): Candidate => {
  const sorted = candidates.toSorted(
    (a, b) =>
      withinTier(schedule, a) - withinTier(schedule, b) ||
      (schedule === "expiring_soonest"
        ? (a.expiresMs ?? Number.POSITIVE_INFINITY) - (b.expiresMs ?? Number.POSITIVE_INFINITY)
        : 0) ||
      a.account.id.localeCompare(b.account.id),
  );
  const first = sorted[0]!;
  const eligible = sorted.filter(
    (candidate) =>
      withinTier(schedule, candidate) === withinTier(schedule, first) &&
      (schedule !== "expiring_soonest" || candidate.expiresMs === first.expiresMs),
  );
  if (schedule === "one_at_a_time") return first;
  const poolScores = scores.get(pool) ?? new Map<AccountId, number>();
  scores.set(pool, poolScores);
  let total = 0;
  let best = Number.NEGATIVE_INFINITY;
  let selected = first;
  for (const candidate of eligible) {
    const weight = candidate.account.weight * (schedule === "your_order" ? 1 : candidate.headroom);
    total += weight;
    const score = (poolScores.get(candidate.account.id) ?? 0) + weight;
    poolScores.set(candidate.account.id, score);
    if (score > best) {
      best = score;
      selected = candidate;
    }
  }
  poolScores.set(selected.account.id, best - total);
  return selected;
};

export const routeAccount = (
  input: AccountRouteInput,
  scores: ScheduleScores,
): AccountRouteDecision | undefined => {
  const members = input.accounts.filter(
    (account) => accountDriverKind(account.kind) === input.driver,
  );
  const skipped: Array<AccountRouteDecision["skipped"][number]> = [];
  const servable: Array<{ readonly candidate: Candidate; readonly availableAt: number }> = [];
  const eligible: Array<Candidate> = [];
  for (const account of members) {
    const instanceId = accountInstanceId(account.id);
    const provider = input.providers.find((entry) => entry.instanceId === instanceId);
    const skip = (reason: AccountRouteSkipReason) =>
      skipped.push({ accountId: account.id, reason });
    if (!account.enabled) {
      skip("disabled");
      continue;
    }
    if (account.state !== "ready") {
      skip("not_ready");
      continue;
    }
    if (
      provider === undefined ||
      !provider.enabled ||
      !provider.installed ||
      provider.auth.status === "unauthenticated" ||
      !isProviderAvailable(provider) ||
      !input.instanceEnabled(instanceId)
    ) {
      skip("unavailable");
      continue;
    }
    const candidate = candidateOf(account, provider, input.model, input.now);
    const cooling = input.coolingUntil(account.id, input.model);
    const limit = exhaustedUsageWindow(provider, input.now, input.model);
    if (cooling !== undefined || limit !== undefined) {
      const resetMs =
        limit === undefined
          ? 0
          : limit.resetsAt === undefined
            ? Number.POSITIVE_INFINITY
            : Date.parse(limit.resetsAt);
      servable.push({
        candidate,
        availableAt: Math.max(cooling ?? 0, Number.isFinite(resetMs) ? resetMs : Infinity),
      });
      skip(cooling !== undefined ? "cooling_down" : "usage_limited");
      continue;
    }
    servable.push({ candidate, availableAt: input.now });
    eligible.push(candidate);
  }

  // Off, an API key never serves a model one of the driver's enabled subscriptions could serve.
  const keysWithheld =
    !input.apiKeyFallback &&
    members.some((account) => account.enabled && !isApiKeyAccountKind(account.kind));
  const allowed = (candidate: Candidate) => candidate.subscription || !keysWithheld;
  for (const candidate of eligible) {
    if (!allowed(candidate))
      skipped.push({ accountId: candidate.account.id, reason: "api_key_withheld" });
  }
  const subscriptions = eligible.filter((candidate) => candidate.subscription);
  const leading =
    subscriptions.length > 0 ? subscriptions : eligible.filter((candidate) => allowed(candidate));

  const decide = (candidate: Candidate, reason: AccountRouteReason): AccountRouteDecision => ({
    accountId: candidate.account.id,
    instanceId: candidate.instanceId,
    reason,
    skipped: skipped.filter((entry) => entry.accountId !== candidate.account.id),
  });

  if (leading.length === 0) {
    // Nothing can serve now: the account that frees up first takes the turn, so the turn waits
    // for that reset like any limited turn instead of failing for want of an account.
    const soonest = servable
      .filter((entry) => allowed(entry.candidate))
      .toSorted(
        (a, b) =>
          a.availableAt - b.availableAt ||
          Number(b.candidate.subscription) - Number(a.candidate.subscription) ||
          a.candidate.account.order - b.candidate.account.order,
      )[0];
    return soonest === undefined ? undefined : decide(soonest.candidate, "soonest_available");
  }

  // A thread that fell to an API key goes back to a subscription as soon as one can serve.
  const last = leading.find((candidate) => candidate.instanceId === input.lastInstanceId);
  if (last !== undefined) return decide(last, "kept_last_account");
  const failover =
    !leading[0]!.subscription && members.some((account) => !isApiKeyAccountKind(account.kind));
  return decide(
    chooseBySchedule(input.schedule, `${input.driver}\u0000${input.model}`, leading, scores),
    failover ? "api_key_failover" : "schedule",
  );
};
