/**
 * Cooldowns keep an account that just failed out of the router's eligible set for a while, a port
 * of Noli's `router/cooldown.rs`. They live in memory on this machine: they expire within minutes
 * (at most the reported reset), each machine sees only its own failures, and a restart that forgets
 * one costs a single failed turn on that account.
 */
import type { AccountId, OrchestrationV2ProviderFailure } from "@noli/contracts";
import * as Context from "effect/Context";
import * as Effect from "effect/Effect";
import * as Layer from "effect/Layer";

export type CooldownCause =
  | "rate_limited"
  | "quota_exhausted"
  | "auth"
  | "not_found"
  | "overloaded";

const SECOND = 1_000;
const MAX_BACKOFF_MS = 30 * 60 * SECOND;

const backoffMs = (failures: number) =>
  Math.min(SECOND * 2 ** Math.min(failures, 11), MAX_BACKOFF_MS);

/** How long an account cools after a failure; `failures` counts the ones before it. */
export const cooldownDelayMs = (
  cause: CooldownCause,
  failures: number,
  now: number,
  resetAtMs?: number,
): number => {
  switch (cause) {
    case "rate_limited":
      return backoffMs(failures);
    case "quota_exhausted":
      return resetAtMs !== undefined && resetAtMs > now ? resetAtMs - now : backoffMs(failures);
    case "auth":
      return MAX_BACKOFF_MS;
    case "not_found":
      return 12 * 60 * 60 * SECOND;
    case "overloaded":
      return 60 * SECOND;
  }
};

/** Claude's weekly buckets that limit one model; every other window limits the whole account. */
const MODEL_USAGE_WINDOWS: Record<string, true> = {
  seven_day_opus: true,
  seven_day_sonnet: true,
  seven_day_overage_included: true,
};

export interface CooldownClass {
  readonly cause: CooldownCause;
  /** A model cooldown keeps the account serving its other models. */
  readonly scope: "account" | "model";
  readonly resetAtMs?: number | undefined;
}

/**
 * Reads the classes the adapters already report. A request the provider refused as invalid says
 * nothing about the account, so it sets no cooldown.
 */
export const classifyFailure = (
  failure: OrchestrationV2ProviderFailure,
): CooldownClass | undefined => {
  switch (failure.class) {
    case "usage_limit": {
      const resetAtMs = failure.resetAt == null ? Number.NaN : Date.parse(failure.resetAt);
      const scope =
        failure.usageLimitWindow !== undefined &&
        MODEL_USAGE_WINDOWS[failure.usageLimitWindow] === true
          ? "model"
          : "account";
      return Number.isFinite(resetAtMs)
        ? { cause: "quota_exhausted", scope, resetAtMs }
        : { cause: "rate_limited", scope };
    }
    case "permission_error":
      return { cause: "auth", scope: "account" };
    case "transport_error":
      return { cause: "overloaded", scope: "account" };
    case "provider_error":
      if (failure.retryable === true) return { cause: "overloaded", scope: "account" };
      return failure.code !== null && /not_found|404/i.test(failure.code)
        ? { cause: "not_found", scope: "model" }
        : undefined;
    case "validation_error":
    case "unknown":
      return undefined;
  }
};

interface CooldownEntry {
  readonly until: number;
  readonly failures: number;
}

/** Keyed by account and model; the empty model is the whole account. */
export type CooldownTable = Map<string, CooldownEntry>;

const keyOf = (accountId: AccountId, model: string) => `${accountId}\u0000${model}`;

export const noteFailure = (
  table: CooldownTable,
  accountId: AccountId,
  model: string,
  failure: OrchestrationV2ProviderFailure,
  now: number,
): void => {
  const cooldown = classifyFailure(failure);
  if (cooldown === undefined) return;
  // A quiet half hour after a cooldown ends starts the backoff over.
  for (const [key, entry] of table) {
    if (entry.until + MAX_BACKOFF_MS <= now) table.delete(key);
  }
  const key = keyOf(accountId, cooldown.scope === "model" ? model : "");
  const failures = table.get(key)?.failures ?? 0;
  const until = now + cooldownDelayMs(cooldown.cause, failures, now, cooldown.resetAtMs);
  table.set(key, { until: Math.max(until, table.get(key)?.until ?? 0), failures: failures + 1 });
};

/** A turn that ran clears the account's own cooldown and the one for its model. */
export const noteSuccess = (table: CooldownTable, accountId: AccountId, model: string): void => {
  table.delete(keyOf(accountId, ""));
  table.delete(keyOf(accountId, model));
};

/** When the account can serve the model again, or undefined when it can now. */
export const coolingUntil = (
  table: ReadonlyMap<string, CooldownEntry>,
  accountId: AccountId,
  model: string,
  now: number,
): number | undefined => {
  const until = Math.max(
    table.get(keyOf(accountId, ""))?.until ?? 0,
    table.get(keyOf(accountId, model))?.until ?? 0,
  );
  return until > now ? until : undefined;
};

export class AccountCooldowns extends Context.Service<
  AccountCooldowns,
  {
    readonly noteFailure: (input: {
      readonly accountId: AccountId;
      readonly model: string;
      readonly failure: OrchestrationV2ProviderFailure;
      readonly now: number;
    }) => Effect.Effect<void>;
    readonly noteSuccess: (accountId: AccountId, model: string) => Effect.Effect<void>;
    /** When each account can serve a model again, as of `now`. */
    readonly read: Effect.Effect<
      (accountId: AccountId, model: string, now: number) => number | undefined
    >;
  }
>()("noli/routing/AccountCooldowns") {}

export const layer = Layer.sync(AccountCooldowns, () => {
  const table: CooldownTable = new Map();
  return AccountCooldowns.of({
    noteFailure: Effect.fn("AccountCooldowns.noteFailure")(function* (input) {
      yield* Effect.sync(() =>
        noteFailure(table, input.accountId, input.model, input.failure, input.now),
      );
    }),
    noteSuccess: Effect.fn("AccountCooldowns.noteSuccess")(function* (accountId, model) {
      yield* Effect.sync(() => noteSuccess(table, accountId, model));
    }),
    read: Effect.sync(() => {
      const snapshot = new Map(table);
      return (accountId: AccountId, model: string, now: number) =>
        coolingUntil(snapshot, accountId, model, now);
    }),
  });
});
