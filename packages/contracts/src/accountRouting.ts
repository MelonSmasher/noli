import * as Effect from "effect/Effect";
import * as Schema from "effect/Schema";
import { AccountId, type AccountKind } from "./accounts.ts";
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

/** How the router picks among a harness's eligible accounts when the thread's last one cannot serve. */
export const AccountSchedule = Schema.Literals([
  "your_order",
  "one_at_a_time",
  "balanced",
  "expiring_soonest",
]);
export type AccountSchedule = typeof AccountSchedule.Type;

export const DEFAULT_ACCOUNT_SCHEDULE: AccountSchedule = "your_order";

export const AccountRoutingSettings = Schema.Struct({
  /** By driver; a driver without an entry uses Your order. */
  schedules: Schema.Record(ProviderDriverKind, AccountSchedule).pipe(
    Schema.withDecodingDefault(Effect.succeed({})),
  ),
  /** Off: a model a subscription can serve never runs on an API key, even when every subscription is limited. */
  apiKeyFallback: Schema.Boolean.pipe(Schema.withDecodingDefault(Effect.succeed(false))),
});
export type AccountRoutingSettings = typeof AccountRoutingSettings.Type;

export const accountScheduleFor = (
  settings: AccountRoutingSettings,
  driver: ProviderDriverKind,
): AccountSchedule => settings.schedules[driver] ?? DEFAULT_ACCOUNT_SCHEDULE;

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
  schedule: AccountSchedule,
  reason: AccountRouteReason,
  skipped: Schema.Array(Schema.Struct({ accountId: AccountId, reason: AccountRouteSkipReason })),
});
export type OrchestrationV2AccountRoute = typeof OrchestrationV2AccountRoute.Type;
