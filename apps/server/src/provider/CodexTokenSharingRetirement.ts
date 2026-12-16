import { accountIdOfInstance, type ProviderInstanceId } from "@noli/contracts";
import * as Effect from "effect/Effect";
import * as Layer from "effect/Layer";

import * as AccountStore from "../accounts/AccountStore.ts";
import * as ServerSettings from "../serverSettings.ts";
import * as ProviderCredentialStore from "./ProviderCredentialStore.ts";

/** The vault namespaces the retired ChatGPT token sharing kept per instance. */
const RETIRED_NAMESPACES = ["codex-chatgpt", "codex-chatgpt-registration"];

export const RETIRED_SIGN_IN_DETAIL =
  "Codex no longer shares a ChatGPT sign-in. Sign in again in Settings → Providers.";

const retiredConfig = (config: unknown) => {
  if (typeof config !== "object" || config === null) return undefined;
  const { setupMode, ...rest } = config as Record<string, unknown>;
  return setupMode === "managed" ? rest : undefined;
};

/**
 * Port plan §6.1 retired Noli's own ChatGPT token sharing: a Codex instance still set to it
 * becomes a plain Codex account waiting for its sign-in, and its sharing credentials leave the
 * vault. Settings are rewritten last, so an interrupted run repeats on the next start.
 */
export const retireCodexTokenSharing = Effect.fn("CodexTokenSharingRetirement.retire")(
  function* () {
    const settings = yield* ServerSettings.ServerSettingsService;
    const accounts = yield* AccountStore.AccountStore;
    const retired = Object.entries((yield* settings.getSettings).providerInstances).flatMap(
      ([instanceId, instance]) => {
        const config = instance.driver === "codex" ? retiredConfig(instance.config) : undefined;
        return config === undefined
          ? []
          : [{ instanceId: instanceId as ProviderInstanceId, instance: { ...instance, config } }];
      },
    );
    if (retired.length === 0) return;
    yield* Effect.logInfo("Retiring Codex ChatGPT token sharing", { instances: retired.length });
    for (const { instanceId, instance } of retired) {
      for (const namespace of RETIRED_NAMESPACES) {
        yield* (yield* ProviderCredentialStore.make(namespace, instanceId)).remove;
      }
      const accountId = accountIdOfInstance(instanceId);
      if (accountId !== undefined) {
        yield* accounts.reportSignIn(accountId, {
          status: "unauthenticated",
          detail: RETIRED_SIGN_IN_DETAIL,
        });
      }
      yield* settings.updateProviderInstance({ operation: "upsert", instanceId, instance });
    }
  },
);

export const layer = Layer.effectDiscard(
  retireCodexTokenSharing().pipe(
    Effect.catchCause((cause) =>
      Effect.logError("Could not retire Codex ChatGPT token sharing", cause),
    ),
  ),
);
