import * as Effect from "effect/Effect";
import * as Layer from "effect/Layer";
import * as ProviderAdapter from "@noli/provider-core/server/ProviderAdapter";

import * as RuntimePolicy from "../orchestration-v2/RuntimePolicy.ts";
import { ROLE_READ_COMMANDS } from "./roleLimits.ts";
import * as RoleThreads from "./RoleThreads.ts";

/**
 * A role child's sandbox: reads anywhere, writes nowhere, nothing asks. `readCommands` is Noli's
 * own key; adapters without a shell allowlist ignore it.
 */
export const ROLE_SANDBOX_POLICY = {
  type: "readOnly",
  access: { type: "fullAccess" },
  readCommands: ROLE_READ_COMMANDS,
} as const;

/** Lays the read-only role policy over every turn of a role thread, resumed runs included. */
export const layer: Layer.Layer<
  RuntimePolicy.RuntimePolicyV2,
  never,
  RuntimePolicy.RuntimePolicyV2 | RoleThreads.RoleThreads
> = Layer.effect(
  RuntimePolicy.RuntimePolicyV2,
  Effect.gen(function* () {
    const base = yield* RuntimePolicy.RuntimePolicyV2;
    const roles = yield* RoleThreads.RoleThreads;
    return RuntimePolicy.RuntimePolicyV2.of({
      resolve: Effect.fn("RuntimePolicyV2.resolveForRole")(function* (input) {
        const policy = yield* base.resolve(input);
        if ((yield* roles.roleOf(input.thread.id)) === undefined) return policy;
        return ProviderAdapter.ProviderAdapterV2RuntimePolicy.make({
          ...policy,
          approvalPolicy: "never",
          sandboxPolicy: ROLE_SANDBOX_POLICY,
        });
      }),
    });
  }),
);

/** `policy` with role threads held read-only, beside the role marks it reads. */
export const enforceOn = <E, R>(policy: Layer.Layer<RuntimePolicy.RuntimePolicyV2, E, R>) =>
  layer.pipe(Layer.provide(policy), Layer.provideMerge(RoleThreads.layer));
