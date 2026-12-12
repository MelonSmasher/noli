/**
 * Turns a selection that names "any account" into one of the harness's real account instances.
 * Every path that starts a turn or calls a harness asks here first, so a virtual instance never
 * reaches an adapter; a selection that already names an instance passes through unchanged.
 */
import {
  type AccountId,
  accountScheduleFor,
  anyAccountDriverOf,
  type ModelSelection,
  type OrchestrationV2AccountRoute,
  PROVIDER_DISPLAY_NAMES,
  type ProjectId,
  ProviderDriverKind,
  type ProviderInstanceId,
} from "@noli/contracts";
import * as Context from "effect/Context";
import * as DateTime from "effect/DateTime";
import * as Effect from "effect/Effect";
import * as Layer from "effect/Layer";
import * as Schema from "effect/Schema";

import * as AccountStore from "../accounts/AccountStore.ts";
import * as ProviderInstanceRegistry from "../provider/ProviderInstanceRegistry.ts";
import * as ProviderRegistry from "../provider/ProviderRegistry.ts";
import * as ServerSettings from "../serverSettings.ts";
import * as AccountCooldowns from "./AccountCooldowns.ts";
import { routeAccount, type ScheduleScores } from "./AccountRouter.ts";

export class AccountRouteUnavailableError extends Schema.TaggedError<AccountRouteUnavailableError>()(
  "AccountRouteUnavailableError",
  { driver: ProviderDriverKind },
) {
  override get message(): string {
    const name = PROVIDER_DISPLAY_NAMES[this.driver] ?? this.driver;
    return `No ${name} account is signed in and enabled. Add or enable one in Settings → Providers.`;
  }
}

export interface AccountResolveInput {
  readonly selection: ModelSelection;
  readonly projectId: ProjectId | null;
  /** The instance the thread last ran on; the router keeps it while it can serve. */
  readonly lastInstanceId?: ProviderInstanceId | undefined;
  /**
   * Accounts treated as cooling with no end, such as the one a turn just failed on, before the
   * cooldown feed has recorded that failure.
   */
  readonly excludeAccountIds?: ReadonlyArray<AccountId> | undefined;
}

export interface AccountResolution {
  readonly selection: ModelSelection;
  /** Present only when the router chose the account. */
  readonly route?: OrchestrationV2AccountRoute;
}

export class AccountResolver extends Context.Service<
  AccountResolver,
  {
    readonly resolve: (
      input: AccountResolveInput,
    ) => Effect.Effect<AccountResolution, AccountRouteUnavailableError>;
  }
>()("noli/routing/AccountResolver") {}

export const make = Effect.gen(function* () {
  const accounts = yield* AccountStore.AccountStore;
  const providers = yield* ProviderRegistry.ProviderRegistry;
  const instances = yield* ProviderInstanceRegistry.ProviderInstanceRegistry;
  const settings = yield* ServerSettings.ServerSettingsService;
  const cooldowns = yield* AccountCooldowns.AccountCooldowns;
  const scores: ScheduleScores = new Map();
  return AccountResolver.of({
    resolve: Effect.fn("AccountResolver.resolve")(function* (input) {
      const driver = anyAccountDriverOf(input.selection.instanceId);
      // A registered instance under a driver's id is that instance, not "any account".
      if (
        driver === undefined ||
        (yield* instances.getInstance(input.selection.instanceId)) !== undefined
      ) {
        return { selection: input.selection };
      }
      const current = yield* settings.getSettings.pipe(Effect.orDie);
      const now = DateTime.toEpochMillis(yield* DateTime.now);
      const coolingUntil = yield* cooldowns.read;
      const schedule = accountScheduleFor(current.accountRouting, driver);
      const decision = routeAccount(
        {
          driver,
          model: input.selection.model,
          accounts: yield* accounts.list,
          providers: yield* providers.getProviders,
          schedule,
          apiKeyFallback: current.accountRouting.apiKeyFallback,
          lastInstanceId: input.lastInstanceId,
          now,
          coolingUntil: (accountId, model) =>
            input.excludeAccountIds?.includes(accountId) === true
              ? Number.POSITIVE_INFINITY
              : coolingUntil(accountId, model, now),
          // The account's own switch covers this machine; a project can still switch it off.
          instanceEnabled: (instanceId) =>
            input.projectId === null ||
            current.projectSettingsOverrides[input.projectId]?.providerInstances?.[instanceId]
              ?.enabled !== false,
        },
        scores,
      );
      if (decision === undefined) return yield* new AccountRouteUnavailableError({ driver });
      return {
        selection: { ...input.selection, instanceId: decision.instanceId },
        route: {
          requestedInstanceId: input.selection.instanceId,
          accountId: decision.accountId,
          schedule,
          reason: decision.reason,
          skipped: decision.skipped,
        },
      };
    }),
  });
});

/** Carries the one in-memory cooldown table; layers memoize by reference, so the feed shares it. */
export const layer = Layer.effect(AccountResolver, make).pipe(
  Layer.provideMerge(AccountCooldowns.layer),
);
