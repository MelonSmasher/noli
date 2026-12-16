import * as Effect from "effect/Effect";
import * as Schema from "effect/Schema";
import { AccountId, type AccountKind } from "./accounts.ts";
import { AutoEffortPolicy, AutoModelPolicy, isAutoModelSelection } from "./autoSelection.ts";
import { ModelSelection } from "./modelSelection.ts";
import { ProviderDriverKind, ProviderInstanceId } from "./providerInstance.ts";

/** Harnesses whose accounts the router chooses between. */
export const ANY_ACCOUNT_DRIVERS: ReadonlyArray<ProviderDriverKind> = [
  "codex",
  "claudeAgent",
  "antigravity",
].map((driver) => ProviderDriverKind.make(driver));

/**
 * "Any account" for a harness is a virtual instance whose id is the driver's own id. The router
 * maps it to one of the driver's `account-<uuid>` instances for each turn; no adapter has it.
 */
export const anyAccountInstanceId = (driver: ProviderDriverKind): ProviderInstanceId =>
  ProviderInstanceId.make(driver);

export const anyAccountDriverOf = (instanceId: string): ProviderDriverKind | undefined =>
  ANY_ACCOUNT_DRIVERS.find((driver) => driver === instanceId);

/** API keys are metered; every other harness account is a subscription. */
export const isApiKeyAccountKind = (kind: AccountKind): boolean => kind.endsWith("-api-key");

/** The instance a thread's pick runs on: the pick itself, or for "any account" the account it last ran on. */
export const threadRunInstanceId = (thread: {
  readonly modelSelection: { readonly instanceId: ProviderInstanceId };
  readonly providerInstanceId: ProviderInstanceId;
}): ProviderInstanceId =>
  anyAccountDriverOf(thread.modelSelection.instanceId) === undefined
    ? thread.modelSelection.instanceId
    : thread.providerInstanceId;

/**
 * How the router picks among a harness's eligible accounts when the thread's last one cannot serve.
 * The literals' order is the picker's order.
 */
export const AccountSchedule = Schema.Literals([
  "your_order",
  "one_at_a_time",
  "balanced",
  "expiring_soonest",
  "save_for_later",
  "lowest_cost",
]);
export type AccountSchedule = typeof AccountSchedule.Type;

export const DEFAULT_ACCOUNT_SCHEDULE: AccountSchedule = "your_order";

/** When a turn moves to the next model in the fallback chain. */
export const FallbackTriggers = Schema.Struct({
  /** The account is rate limited. A usage limit follows the `onUsageLimit` setting instead. */
  limitReached: Schema.Boolean.pipe(Schema.withDecodingDefault(Effect.succeed(true))),
  /** The model is unavailable: not found, disabled, or its accounts failed to authenticate. */
  unavailable: Schema.Boolean.pipe(Schema.withDecodingDefault(Effect.succeed(true))),
  /** Every account for the model is overloaded. */
  overloaded: Schema.Boolean.pipe(Schema.withDecodingDefault(Effect.succeed(false))),
});
export type FallbackTriggers = typeof FallbackTriggers.Type;

/** Whether a thread that fell back returns to its own model at the next user turn. */
export const SwitchBack = Schema.Literals(["when_available", "never"]);
export type SwitchBack = typeof SwitchBack.Type;

/**
 * What a turn does when its account reaches a usage limit: continue on another account or model,
 * ask first, or wait for the reset. A rate limit's short backoff follows `switchWhen.limitReached`.
 */
export const UsageLimitAction = Schema.Literals(["move", "ask", "wait"]);
export type UsageLimitAction = typeof UsageLimitAction.Type;

/** Models named for a job other than a thread's turns; see `resolveRoutingRole` for what an unset role uses. */
export const ROUTING_ROLES = ["judge", "review", "council-1", "council-2", "council-3"] as const;
export type RoutingRole = (typeof ROUTING_ROLES)[number];

export const RoutingRoles = Schema.Struct({
  judge: Schema.optionalKey(ModelSelection),
  review: Schema.optionalKey(ModelSelection),
  "council-1": Schema.optionalKey(ModelSelection),
  "council-2": Schema.optionalKey(ModelSelection),
  "council-3": Schema.optionalKey(ModelSelection),
});
export type RoutingRoles = typeof RoutingRoles.Type;

/** Noli's role fallback: review uses the main model when unset; a council seat is only itself. Auto is never a role model. */
export const resolveRoutingRole = (
  policy: RoutingPolicy,
  defaultModelSelection: ModelSelection | null,
  role: RoutingRole,
): { readonly selection: ModelSelection; readonly inherited: boolean } | undefined => {
  const own = policy.roles[role];
  if (own !== undefined) return { selection: own, inherited: false };
  if (
    role !== "review" ||
    defaultModelSelection === null ||
    isAutoModelSelection(defaultModelSelection)
  ) {
    return undefined;
  }
  return { selection: defaultModelSelection, inherited: true };
};

/**
 * Automatic prewalk (plan §6.6): the judge that rates effort also routes the task. `on` arms a
 * turn it routes to `prewalk` as Plan first would; `suggest` offers Plan first instead.
 */
export const AutoPrewalkMode = Schema.Literals(["off", "suggest", "on"]);
export type AutoPrewalkMode = typeof AutoPrewalkMode.Type;

/**
 * Prewalk: an armed turn plans on `from`, then the implementation turn is sent on `into`.
 * An empty side means the thread's own selection, so by default both stay on the thread's model.
 */
export const PrewalkPolicy = Schema.Struct({
  from: Schema.optionalKey(ModelSelection),
  into: Schema.optionalKey(ModelSelection),
  auto: AutoPrewalkMode.pipe(Schema.withDecodingDefault(Effect.succeed("off" as const))),
});
export type PrewalkPolicy = typeof PrewalkPolicy.Type;

/** The routing policy; the settings key keeps its older name, `accountRouting`, so saved settings decode. */
export const RoutingPolicy = Schema.Struct({
  /** By driver; a driver without an entry uses Your order. */
  schedules: Schema.Record(ProviderDriverKind, AccountSchedule).pipe(
    Schema.withDecodingDefault(Effect.succeed({})),
  ),
  /** Off: a model a subscription can serve never runs on an API key, even when every subscription is limited. */
  apiKeyFallback: Schema.Boolean.pipe(Schema.withDecodingDefault(Effect.succeed(false))),
  /** Tried in order after `fallbackModelSelection`, the chain's first entry. */
  fallbackModels: Schema.Array(ModelSelection).pipe(Schema.withDecodingDefault(Effect.succeed([]))),
  switchWhen: FallbackTriggers.pipe(Schema.withDecodingDefault(Effect.succeed({}))),
  switchBack: SwitchBack.pipe(
    Schema.withDecodingDefault(Effect.succeed("when_available" as const)),
  ),
  roles: RoutingRoles.pipe(Schema.withDecodingDefault(Effect.succeed({}))),
  prewalk: PrewalkPolicy.pipe(Schema.withDecodingDefault(Effect.succeed({}))),
  autoEffort: AutoEffortPolicy.pipe(Schema.withDecodingDefault(Effect.succeed({}))),
  autoModel: AutoModelPolicy.pipe(Schema.withDecodingDefault(Effect.succeed({}))),
});
export type RoutingPolicy = typeof RoutingPolicy.Type;

export const accountScheduleFor = (
  policy: RoutingPolicy,
  driver: ProviderDriverKind,
): AccountSchedule => policy.schedules[driver] ?? DEFAULT_ACCOUNT_SCHEDULE;

/** The fallback chain for threads: `fallbackModelSelection` first, then the policy's further models. */
export const fallbackModelChain = (settings: {
  readonly fallbackModelSelection: ModelSelection | null;
  readonly accountRouting: RoutingPolicy;
}): ReadonlyArray<ModelSelection> =>
  settings.fallbackModelSelection === null
    ? settings.accountRouting.fallbackModels
    : [settings.fallbackModelSelection, ...settings.accountRouting.fallbackModels];

/** Why an account could not take the turn. */
export const AccountRouteSkipReason = Schema.Literals([
  "disabled",
  "not_ready",
  "unavailable",
  "cooling_down",
  "usage_limited",
  "api_key_withheld",
]);
export type AccountRouteSkipReason = typeof AccountRouteSkipReason.Type;

/**
 * Why the chosen account took the turn: the thread's last account was kept, the schedule picked
 * it, every subscription was out so an API key took it, or nothing was eligible and it frees up
 * soonest.
 */
export const AccountRouteReason = Schema.Literals([
  "kept_last_account",
  "schedule",
  "api_key_failover",
  "soonest_available",
]);
export type AccountRouteReason = typeof AccountRouteReason.Type;

/** What the router decided for a run whose selection named "any account". */
export const OrchestrationV2AccountRoute = Schema.Struct({
  requestedInstanceId: ProviderInstanceId,
  accountId: AccountId,
  /**
   * The account's kind when routed, so the turn's cost keeps its class if the account goes. A
   * plain string on the wire: kinds grow, and an older client must still read the run.
   */
  accountKind: Schema.optional(Schema.String.check(Schema.isMaxLength(64))),
  schedule: AccountSchedule,
  reason: AccountRouteReason,
  skipped: Schema.Array(Schema.Struct({ accountId: AccountId, reason: AccountRouteSkipReason })),
});
export type OrchestrationV2AccountRoute = typeof OrchestrationV2AccountRoute.Type;
