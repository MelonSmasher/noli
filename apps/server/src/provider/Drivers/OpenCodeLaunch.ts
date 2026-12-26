import type { AccountEndpoint, OrchestrationV2ProviderFailure } from "@noli/contracts";
import type * as ProviderAdapter from "@noli/provider-core/server/ProviderAdapter";
import * as Effect from "effect/Effect";
import * as Stream from "effect/Stream";

import type { OpenCodeManagedHome } from "../managedHomes.ts";
import { OPENCODE_KEY_VARIABLE, opencodeLaunchConfig } from "../opencodeConfig.ts";

/**
 * The environment of one instance's `opencode serve`: its private home, the quiet switches, its
 * config in `OPENCODE_CONFIG_CONTENT` and its account's key, which only this process receives.
 * Undefined when the endpoint listed no model to configure.
 */
export const openCodeLaunchEnvironment = (input: {
  readonly accountId: string;
  readonly label: string;
  readonly endpoint: AccountEndpoint;
  readonly home: OpenCodeManagedHome;
  readonly environment: NodeJS.ProcessEnv;
  readonly apiKey: string | undefined;
}): NodeJS.ProcessEnv | undefined => {
  const model = input.endpoint.models[0];
  if (model === undefined) return undefined;
  const { env, configContent } = opencodeLaunchConfig({
    account: { id: input.accountId, label: input.label, ...input.endpoint },
    model,
    home: input.home,
    environment: input.environment,
  });
  return {
    ...env,
    OPENCODE_CONFIG_CONTENT: configContent,
    ...(input.apiKey === undefined ? {} : { [OPENCODE_KEY_VARIABLE]: input.apiKey }),
  };
};

/**
 * OpenCode reports an endpoint's 429 as a spent allowance. A custom endpoint has no allowance Noli
 * can read or wait out, so the account cools as rate limited instead. A 402 stays a provider error.
 */
const rateLimited = (failure: OrchestrationV2ProviderFailure): OrchestrationV2ProviderFailure =>
  failure.reason === "usage_limit" ? { ...failure, reason: "rate_limited" } : failure;

export const endpointFailureEvent = (
  event: ProviderAdapter.ProviderAdapterEvent,
): ProviderAdapter.ProviderAdapterEvent => {
  if (event.type === "turn.terminal" && event.status === "failed") {
    return { ...event, failure: rateLimited(event.failure) };
  }
  if (event.type === "turn_item.updated" && event.turnItem.type === "error") {
    return {
      ...event,
      turnItem: { ...event.turnItem, failure: rateLimited(event.turnItem.failure) },
    };
  }
  return event;
};

/** The adapter with every session's failures read as an endpoint's. */
export const withEndpointFailures = (
  adapter: ProviderAdapter.ProviderAdapter["Service"],
): ProviderAdapter.ProviderAdapter["Service"] => ({
  ...adapter,
  openSession: (input) =>
    adapter.openSession(input).pipe(
      Effect.map((runtime) => {
        const subscribeEvents = runtime.subscribeEvents;
        return {
          ...runtime,
          events: Stream.map(runtime.events, endpointFailureEvent),
          ...(subscribeEvents === undefined
            ? {}
            : {
                subscribeEvents: (accept) =>
                  Effect.map(subscribeEvents(accept), (subscription) => ({
                    ...subscription,
                    events: Stream.map(subscription.events, endpointFailureEvent),
                  })),
              }),
        };
      }),
    ),
});
