import { accountIdOfInstance } from "@noli/contracts";
import * as Effect from "effect/Effect";
import * as Layer from "effect/Layer";
import * as Stream from "effect/Stream";

import * as ProviderRegistry from "../provider/ProviderRegistry.ts";
import * as AccountStore from "./AccountStore.ts";

/**
 * The existing sign-in screens sign in through an account's provider instance; its status is what
 * makes the account ready, with the email and plan the harness reports, or asks for a sign-in again.
 */
export const layer = Layer.effectDiscard(
  Effect.gen(function* () {
    const store = yield* AccountStore.AccountStore;
    const registry = yield* ProviderRegistry.ProviderRegistry;
    yield* registry.streamChanges.pipe(
      Stream.runForEach((providers) =>
        Effect.forEach(
          providers,
          (provider) => {
            const accountId = accountIdOfInstance(provider.instanceId);
            if (accountId === undefined) return Effect.void;
            return store.reportSignIn(accountId, {
              status: provider.auth.status,
              email: provider.auth.email,
              plan: provider.auth.label,
            });
          },
          { discard: true },
        ).pipe(
          Effect.catch((cause) => Effect.logError("Could not record an account's sign-in", cause)),
        ),
      ),
      Effect.forkScoped,
    );
  }),
);
