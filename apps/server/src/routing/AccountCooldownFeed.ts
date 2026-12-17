/**
 * Feeds the cooldown table from the `reason` each adapter gives a failure: an error item on a run
 * cools the run's account as its reason says, and a run that completes clears it. A credential
 * that changes lifts the account's refused sign-in.
 */
import {
  type AccountId,
  accountIdOfInstance,
  type OrchestrationV2DomainEvent,
} from "@noli/contracts";
import { sameModelNames } from "@noli/shared/usageLimits";
import * as DateTime from "effect/DateTime";
import * as Effect from "effect/Effect";
import * as Layer from "effect/Layer";
import * as Stream from "effect/Stream";

import * as AccountStore from "../accounts/AccountStore.ts";
import * as Orchestrator from "../orchestration-v2/Orchestrator.ts";
import * as ProjectionStore from "../orchestration-v2/ProjectionStore.ts";
import * as ProviderRegistry from "../provider/ProviderRegistry.ts";
import { forkParked } from "../serverActivation.ts";
import * as AccountCooldowns from "./AccountCooldowns.ts";

/** Error items are updated in place; each counts once. */
const SEEN_ERROR_ITEMS = 256;

export const layer = Layer.effectDiscard(
  Effect.gen(function* () {
    const orchestrator = yield* Orchestrator.OrchestratorV2;
    const projections = yield* ProjectionStore.ProjectionStoreV2;
    const cooldowns = yield* AccountCooldowns.AccountCooldowns;
    const accounts = yield* AccountStore.AccountStore;
    const providers = yield* ProviderRegistry.ProviderRegistry;
    const seen = new Set<string>();
    const generations = new Map<AccountId, number>();
    const followCredentials = Stream.runForEach(accounts.changes, (list) =>
      Effect.forEach(
        // A removed account's generation goes with it.
        (() => {
          const present = new Set(list.map((account) => account.id));
          for (const id of generations.keys()) if (!present.has(id)) generations.delete(id);
          return list;
        })(),
        (account) => {
          const previous = generations.get(account.id);
          generations.set(account.id, account.credentialGeneration);
          return previous !== undefined && account.credentialGeneration > previous
            ? cooldowns.clearAuth(account.id)
            : Effect.void;
        },
        { discard: true },
      ),
    );
    const observe = Effect.fn("AccountCooldownFeed.observe")(function* (
      event: OrchestrationV2DomainEvent,
    ) {
      if (event.type === "run.updated" && event.payload.status === "completed") {
        const accountId = accountIdOfInstance(event.payload.providerInstanceId);
        if (accountId === undefined) return;
        // A cooldown noted under the model's alias, such as a harness default, ends with it too.
        const provider = (yield* providers.getProviders).find(
          (candidate) => candidate.instanceId === event.payload.providerInstanceId,
        );
        yield* Effect.forEach(
          sameModelNames(provider, event.payload.modelSelection.model),
          (model) => cooldowns.noteSuccess(accountId, model),
          { discard: true },
        );
        return;
      }
      if (
        event.type !== "turn-item.updated" ||
        event.payload.type !== "error" ||
        event.payload.runId === null ||
        seen.has(event.payload.id)
      ) {
        return;
      }
      seen.add(event.payload.id);
      if (seen.size > SEEN_ERROR_ITEMS) seen.delete(seen.values().next().value!);
      const run = yield* projections.getRun(event.threadId, event.payload.runId);
      const accountId = run === undefined ? undefined : accountIdOfInstance(run.providerInstanceId);
      if (run === undefined || accountId === undefined) return;
      yield* cooldowns.noteFailure({
        accountId,
        model: run.modelSelection.model,
        failure: event.payload.failure,
        now: DateTime.toEpochMillis(yield* DateTime.now),
      });
    });
    yield* forkParked(
      followCredentials.pipe(
        Effect.catchCause((cause) =>
          Effect.logWarning("routing.account-cooldown.credentials-failed", { cause }),
        ),
      ),
    );
    yield* forkParked(
      Stream.runForEach(orchestrator.streamDomainEvents, (event) =>
        observe(event).pipe(
          Effect.catchCause((cause) =>
            Effect.logWarning("routing.account-cooldown.observe-failed", { cause }),
          ),
        ),
      ),
    );
  }),
);
