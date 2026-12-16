import {
  forgejoDefaultKey,
  isSourceControlProfileKind,
  type EnvironmentId,
  type ServerConfig,
  WS_METHODS,
} from "@noli/contracts";
import * as Equal from "effect/Equal";
import { Atom, AsyncResult } from "effect/reactivity";

import type { EnvironmentRegistry } from "../connection/registry.ts";
import {
  createEnvironmentRpcCommand,
  createEnvironmentRpcQueryAtomFamily,
  createEnvironmentRpcSubscriptionAtomFamily,
} from "./runtime.ts";

/** One environment's accounts: the list, and the changes a client may ask for. */
export function createAccountsEnvironmentAtoms<R, E>(
  runtime: Atom.AtomRuntime<EnvironmentRegistry | R, E>,
  config?: (id: EnvironmentId) => Atom.Atom<ServerConfig | null>,
) {
  const list = createEnvironmentRpcSubscriptionAtomFamily(runtime, {
    label: "environment-data:accounts:list",
    tag: WS_METHODS.accountsList,
    idleTtlMs: 5_000,
  });
  return {
    list,
    add: createEnvironmentRpcCommand(runtime, {
      label: "environment-data:accounts:add",
      tag: WS_METHODS.accountsAdd,
    }),
    update: createEnvironmentRpcCommand(runtime, {
      label: "environment-data:accounts:update",
      tag: WS_METHODS.accountsUpdate,
    }),
    remove: createEnvironmentRpcCommand(runtime, {
      label: "environment-data:accounts:remove",
      tag: WS_METHODS.accountsRemove,
    }),
    /** A forge account's device sign-in: start returns the code, wait the signed-in account. */
    startSignIn: createEnvironmentRpcCommand(runtime, {
      label: "environment-data:accounts:sign-in-start",
      tag: WS_METHODS.accountsSignInStart,
    }),
    waitForSignIn: createEnvironmentRpcCommand(runtime, {
      label: "environment-data:accounts:sign-in-wait",
      tag: WS_METHODS.accountsSignInWait,
    }),
    cancelSignIn: createEnvironmentRpcCommand(runtime, {
      label: "environment-data:accounts:sign-in-cancel",
      tag: WS_METHODS.accountsSignInCancel,
    }),
    signInWithToken: createEnvironmentRpcCommand(runtime, {
      label: "environment-data:accounts:sign-in-token",
      tag: WS_METHODS.accountsSignInWithToken,
    }),
    /** The forge account a write in a checkout acts as, from the server's binding for it. */
    forgeActing: createEnvironmentRpcQueryAtomFamily(runtime, {
      label: "environment-data:accounts:forge-acting",
      tag: WS_METHODS.accountsForgeActing,
      staleTimeMs: 30_000,
      refreshTrigger: ({ environmentId, input }) =>
        Atom.make((get) => {
          const settings = config ? get(config(environmentId))?.settings : undefined;
          if ("projectId" in input && isSourceControlProfileKind(input.kind)) {
            const ids = settings?.sourceControlProfileIds;
            const id =
              ids?.[input.kind + ":" + input.projectId] ??
              ids?.[input.kind === "forgejo" ? forgejoDefaultKey(input.host) : input.kind];
            return [id, id ? settings?.sourceControlProfiles[id] : null];
          }
          const view = AsyncResult.getOrElse(get(list({ environmentId, input: {} })), () => null);
          const host = "host" in input ? input.host : undefined;
          const binding = (values: Readonly<Record<string, unknown>> | undefined) =>
            host ? values?.[host] : values;
          return [
            settings?.useOwnForgeLogin,
            input.kind === "github" ? settings?.sourceControlHosts.github : undefined,
            binding(settings?.pausedForgeHosts),
            binding(settings?.forgeHostAccounts),
            binding(settings?.localForgeHostAccounts),
            "projectId" in input
              ? binding(settings?.projectSettingsOverrides[input.projectId]?.forgeHostAccounts)
              : Object.entries(settings?.projectSettingsOverrides ?? {}).flatMap(([id, o]) =>
                  o.forgeHostAccounts ? [[id, o.forgeHostAccounts]] : [],
                ),
            view?.accounts
              .filter(
                (a) =>
                  a.kind === input.kind && (!host || !a.identity.host || a.identity.host === host),
              )
              .map((a) => [a.id, a.enabled, a.state, a.identity.login, a.awaitingFleetCredential]),
          ];
        }).pipe(Atom.withEquality(Equal.equals)),
    }),
  };
}
