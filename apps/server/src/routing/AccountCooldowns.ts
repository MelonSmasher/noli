/**
 * Cooldowns keep an account that just failed out of the router's eligible set for a while, a port
 * of Noli's `router/cooldown.rs`. They live in memory on this machine: they expire within minutes
 * (at most the reported reset), each machine sees only its own failures, and a restart that forgets
 * one costs a single failed turn on that account.
 */
import type {
  AccountId,
  OrchestrationV2ProviderFailure,
  OrchestrationV2ProviderFailureReason,
} from "@noli/contracts";
import * as Context from "effect/Context";
import * as Effect from "effect/Effect";
import * as Layer from "effect/Layer";

/** The failure reasons that cool an account; a rejected request or prompt says nothing about it. */
export type CooldownCause = Exclude<
  OrchestrationV2ProviderFailureReason,
  "validation" | "refused_prompt" | "other"
>;

const SECOND = 1_000;
const MAX_BACKOFF_MS = 30 * 60 * SECOND;
/** A provider's own retry time counts for at least this long, as in Noli. */
const MIN_RETRY_HINT_MS = 10 * SECOND;

const backoffMs = (failures: number) =>
  Math.min(SECOND * 2 ** Math.min(failures, 11), MAX_BACKOFF_MS);

const causeDelayMs = (cause: CooldownCause, failures: number, resetMs: number | undefined) => {
  switch (cause) {
    case "rate_limited":
      return backoffMs(failures);
    case "usage_limit":
      return resetMs ?? backoffMs(failures);
    case "auth":
    case "forbidden":
      return MAX_BACKOFF_MS;
    case "not_found":
      return 12 * 60 * 60 * SECOND;
    case "overloaded":
    case "transient":
      return 60 * SECOND;
  }
};

/**
 * How long an account cools after a failure, Noli's `cooldown.rs` `deadline`; `failures` counts
 * the ones before it. A reported reset outlasts the cause's own delay.
 */
export const cooldownDelayMs = (
  cause: CooldownCause,
  failures: number,
  now: number,
  resetAtMs?: number,
): number => {
  const resetMs = resetAtMs !== undefined && resetAtMs > now ? resetAtMs - now : undefined;
  const delayMs = causeDelayMs(cause, failures, resetMs);
  return resetMs === undefined ? delayMs : Math.max(delayMs, resetMs, MIN_RETRY_HINT_MS);
};

/**
 * Windows that cool only the failed model; every other window limits the whole account. Claude's
 * weekly buckets limit one model. Antigravity's spent quota group (Gemini, or Claude and GPT) is
 * cooled per model, so the account keeps serving the other group.
 */
const MODEL_USAGE_WINDOWS: Record<string, true> = {
  seven_day_opus: true,
  seven_day_sonnet: true,
  seven_day_overage_included: true,
  antigravity_quota_group: true,
};

export interface CooldownClass {
  readonly cause: CooldownCause;
  /** A model cooldown keeps the account serving its other models. */
  readonly scope: "account" | "model";
  readonly resetAtMs?: number | undefined;
}

/**
 * Reads the reason the adapter classified. A request or prompt the provider refused says nothing
 * about the account, and a failure stored before reasons existed means `other`: neither cools.
 * As in Noli, only a credential failure or an account-wide allowance cools the whole account; a
 * rate limit, overload, transient error or missing model cools that model on it.
 */
export const classifyFailure = (
  failure: OrchestrationV2ProviderFailure,
): CooldownClass | undefined => {
  const reason = failure.reason ?? "other";
  if (reason === "validation" || reason === "refused_prompt" || reason === "other") {
    return undefined;
  }
  const resetAtMs = failure.resetAt == null ? Number.NaN : Date.parse(failure.resetAt);
  const scope =
    reason === "auth" ||
    reason === "forbidden" ||
    (reason === "usage_limit" &&
      (failure.usageLimitWindow === undefined ||
        MODEL_USAGE_WINDOWS[failure.usageLimitWindow] !== true))
      ? "account"
      : "model";
  return Number.isFinite(resetAtMs)
    ? { cause: reason, scope, resetAtMs }
    : { cause: reason, scope };
};

interface CooldownEntry {
  readonly until: number;
  readonly failures: number;
}

/** Keyed by account and model; the empty model is the whole account. */
export type CooldownTable = Map<string, CooldownEntry>;

const keyOf = (accountId: AccountId, model: string) => `${accountId}\u0000${model}`;
// A refused sign-in is kept apart so a new credential can lift it without lifting a usage limit.
const authKeyOf = (accountId: AccountId) => `${accountId}\u0001auth`;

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
  const key =
    cooldown.cause === "auth"
      ? authKeyOf(accountId)
      : keyOf(accountId, cooldown.scope === "model" ? model : "");
  const failures = table.get(key)?.failures ?? 0;
  const until = now + cooldownDelayMs(cooldown.cause, failures, now, cooldown.resetAtMs);
  table.set(key, { until: Math.max(until, table.get(key)?.until ?? 0), failures: failures + 1 });
};

/** A turn that ran clears the account's own cooldown and the one for its model. */
export const noteSuccess = (table: CooldownTable, accountId: AccountId, model: string): void => {
  table.delete(keyOf(accountId, ""));
  table.delete(keyOf(accountId, model));
  table.delete(authKeyOf(accountId));
};

/** A new credential answers a refused sign-in; a usage limit on the account still stands. */
export const clearAuth = (table: CooldownTable, accountId: AccountId): void => {
  table.delete(authKeyOf(accountId));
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
    table.get(authKeyOf(accountId))?.until ?? 0,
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
    readonly clearAuth: (accountId: AccountId) => Effect.Effect<void>;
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
    clearAuth: Effect.fn("AccountCooldowns.clearAuth")(function* (accountId) {
      yield* Effect.sync(() => clearAuth(table, accountId));
    }),
    read: Effect.sync(() => {
      const snapshot = new Map(table);
      return (accountId: AccountId, model: string, now: number) =>
        coolingUntil(snapshot, accountId, model, now);
    }),
  });
});
