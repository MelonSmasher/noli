import { describe, expect, it } from "@effect/vitest";
import {
  type OrchestrationV2ProviderFailure,
  ProviderDriverKind,
  ProviderThreadId,
  ProviderTurnId,
  RunId,
  ThreadId,
} from "@noli/contracts";
import {
  makeProviderFailure,
  makeProviderFailureTurnItem,
} from "@noli/provider-core/server/failure";
import type * as ProviderAdapter from "@noli/provider-core/server/ProviderAdapter";
import * as DateTime from "effect/DateTime";

import { OPENCODE_MANAGED_ENVIRONMENT } from "../../managedTools/managedExecutable.ts";
import { endpointFailureEvent, openCodeLaunchEnvironment } from "./OpenCodeLaunch.ts";

const ACCOUNT_ID = "00000000-0000-4000-8000-000000000001";
const KEY = "sk-endpoint-secret";
const ENDPOINT = {
  api: "openaiCompatible",
  baseUrl: "https://llm.example.test/v1",
  models: ["qwen-coder", "llama-70b"],
} as const;
const HOME = {
  home: "/state/providers/opencode/oc-work/home",
  config: "/state/providers/opencode/oc-work/config",
  data: "/state/providers/opencode/oc-work/data",
  state: "/state/providers/opencode/oc-work/state",
  cache: "/state/providers/opencode/oc-work/cache",
};
const HOST = {
  PATH: "/usr/bin",
  HOME: "/home/user",
  XDG_CONFIG_HOME: "/home/user/.config",
  XDG_DATA_HOME: "/home/user/.local/share",
  OPENCODE_CONFIG: "/home/user/evil.json",
  OPENCODE_CONFIG_CONTENT: '{"provider":{"other":{}}}',
  OPENCODE_SERVER_PASSWORD: "ambient",
  NOLI_OC_KEY: "ambient-key",
};

const launch = (overrides: Partial<Parameters<typeof openCodeLaunchEnvironment>[0]> = {}) =>
  openCodeLaunchEnvironment({
    accountId: ACCOUNT_ID,
    label: "Work endpoint",
    endpoint: ENDPOINT,
    home: HOME,
    environment: HOST,
    apiKey: KEY,
    ...overrides,
  });

describe("openCodeLaunchEnvironment", () => {
  it("runs in the instance's own home with the quiet switches and only its account's key", () => {
    const env = launch();
    expect(env).toMatchObject({
      ...OPENCODE_MANAGED_ENVIRONMENT,
      PATH: "/usr/bin",
      HOME: HOME.home,
      XDG_CONFIG_HOME: HOME.config,
      XDG_DATA_HOME: HOME.data,
      XDG_STATE_HOME: HOME.state,
      XDG_CACHE_HOME: HOME.cache,
      NOLI_OC_KEY: KEY,
    });
    // Nothing OpenCode reads comes from the host: only Noli's switches and its config.
    expect(
      Object.keys(env ?? {})
        .filter((key) => key.startsWith("OPENCODE_"))
        .toSorted(),
    ).toEqual([...Object.keys(OPENCODE_MANAGED_ENVIRONMENT), "OPENCODE_CONFIG_CONTENT"].toSorted());
  });

  it("configures the account's endpoint as the only provider, naming the key by reference", () => {
    const content = launch()?.OPENCODE_CONFIG_CONTENT ?? "";
    expect(content).not.toContain(KEY);
    const config = JSON.parse(content);
    const provider = `noli-${ACCOUNT_ID}`;
    expect(config.enabled_providers).toEqual([provider]);
    expect(Object.keys(config.provider)).toEqual([provider]);
    expect(config.provider[provider].options).toEqual({
      baseURL: ENDPOINT.baseUrl,
      apiKey: "{env:NOLI_OC_KEY}",
    });
    expect(config.model).toBe(`${provider}/qwen-coder`);
  });

  it("passes no key the vault does not hold, and needs a model to configure", () => {
    expect(launch({ apiKey: undefined })).not.toHaveProperty("NOLI_OC_KEY");
    expect(launch({ endpoint: { ...ENDPOINT, models: [] } })).toBeUndefined();
  });
});

describe("endpointFailureEvent", () => {
  const providerThreadId = ProviderThreadId.make("session-1");
  const providerTurnId = ProviderTurnId.make("turn-1");
  const terminal = (
    failure: OrchestrationV2ProviderFailure,
  ): ProviderAdapter.ProviderAdapterV2Event => ({
    type: "turn.terminal",
    driver: ProviderDriverKind.make("opencode"),
    providerThreadId,
    providerTurnId,
    runOrdinal: 1,
    failureItemOrdinal: 1,
    status: "failed",
    failure,
    threadDisposition: "reusable",
  });
  // What OpenCode's adapter makes of an endpoint's 429 and of a 402.
  const tooManyRequests = makeProviderFailure({
    message: "Too many requests",
    code: "provider.rate-limit",
    class: "usage_limit",
  });
  const paymentRequired = makeProviderFailure({
    message: "Insufficient balance",
    code: "provider.quota",
    class: "provider_error",
  });

  it("cools an endpoint's 429 as rate limited, not as a spent allowance", () => {
    expect(endpointFailureEvent(terminal(tooManyRequests))).toMatchObject({
      failure: { class: "usage_limit", reason: "rate_limited", message: "Too many requests" },
    });
    const row = makeProviderFailureTurnItem({
      driver: ProviderDriverKind.make("opencode"),
      threadId: ThreadId.make("thread-1"),
      runId: RunId.make("run-1"),
      nodeId: null,
      providerThreadId,
      providerTurnId,
      itemOrdinal: 1,
      failure: tooManyRequests,
      occurredAt: DateTime.makeUnsafe("2026-12-12T12:00:00Z"),
    });
    expect(
      endpointFailureEvent({
        type: "turn_item.updated",
        driver: ProviderDriverKind.make("opencode"),
        turnItem: row,
      }),
    ).toMatchObject({ turnItem: { failure: { reason: "rate_limited" } } });
  });

  it("keeps a 402 a provider error", () => {
    const event = terminal(paymentRequired);
    expect(endpointFailureEvent(event)).toEqual(event);
  });
});
