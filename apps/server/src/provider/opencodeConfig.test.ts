import * as NodeServices from "@effect/platform-node/NodeServices";
import { describe, expect, it } from "@effect/vitest";
import { ProviderInstanceId } from "@noli/contracts";
import * as Effect from "effect/Effect";
import * as Path from "effect/Path";

import { opencodeManagedHome } from "./managedHomes.ts";
import { opencodeLaunchConfig, type OpenCodeEndpointAccount } from "./opencodeConfig.ts";

const KEY = "sk-endpoint-secret";

const ACCOUNT: OpenCodeEndpointAccount = {
  id: "00000000-0000-4000-8000-000000000001",
  label: "Work endpoint",
  api: "openaiCompatible",
  baseUrl: "https://llm.example.test/v1",
  models: ["qwen-coder", "llama-70b"],
};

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
  OPENCODE_CONFIG_CONTENT: '{"provider":{}}',
  OPENCODE_API_KEY: "ambient",
  opencode_server_password: "ambient",
  NOLI_OC_KEY: KEY,
  BUN_BE_BUN: "1",
};

const launch = (environment: NodeJS.ProcessEnv = HOST) =>
  opencodeLaunchConfig({ account: ACCOUNT, model: "qwen-coder", home: HOME, environment });

describe("opencodeLaunchConfig", () => {
  it("names the key only by reference and enables only the account's provider", () => {
    const { configContent } = launch();
    expect(configContent).not.toContain(KEY);
    const config = JSON.parse(configContent);
    const provider = `noli-${ACCOUNT.id}`;
    expect(config.enabled_providers).toEqual([provider]);
    expect(Object.keys(config.provider)).toEqual([provider]);
    expect(config.provider[provider]).toEqual({
      name: "Work endpoint",
      npm: "@ai-sdk/openai-compatible",
      options: { baseURL: "https://llm.example.test/v1", apiKey: "{env:NOLI_OC_KEY}" },
      models: { "qwen-coder": { name: "qwen-coder" }, "llama-70b": { name: "llama-70b" } },
    });
    expect(config.model).toBe(`${provider}/qwen-coder`);
    expect(config.small_model).toBe(`${provider}/qwen-coder`);
    expect(config.autoupdate).toBe(false);
    expect(config.share).toBe("disabled");
  });

  // Without a limit OpenCode assumes 200,000 tokens and compacts by it.
  it("limits only the models whose endpoint states a context window", () => {
    const { configContent } = opencodeLaunchConfig({
      account: { ...ACCOUNT, contextWindows: { "qwen-coder": 524_288, small: 8_192 } },
      model: "small",
      home: HOME,
      environment: {},
    });
    expect(JSON.parse(configContent).provider[`noli-${ACCOUNT.id}`].models).toEqual({
      "qwen-coder": { name: "qwen-coder", limit: { context: 524_288, output: 32_000 } },
      "llama-70b": { name: "llama-70b" },
      small: { name: "small", limit: { context: 8_192, output: 2_048 } },
    });
  });

  it("lists a chosen model the account's stored list lacks", () => {
    const { configContent } = opencodeLaunchConfig({
      account: ACCOUNT,
      model: "new-model",
      home: HOME,
      environment: {},
    });
    const config = JSON.parse(configContent);
    expect(Object.keys(config.provider[`noli-${ACCOUNT.id}`].models)).toEqual([
      "qwen-coder",
      "llama-70b",
      "new-model",
    ]);
  });

  it("drops ambient OpenCode variables, BUN_BE_BUN and the key, keeps the rest, and isolates every home", () => {
    const { env } = launch();
    expect(
      Object.keys(env)
        .filter((key) => /^opencode_/iu.test(key))
        .toSorted(),
    ).toEqual([
      "OPENCODE_DISABLE_AUTOUPDATE",
      "OPENCODE_DISABLE_CHANNEL_DB",
      "OPENCODE_DISABLE_CLAUDE_CODE",
      "OPENCODE_DISABLE_FREE_MODELS",
      "OPENCODE_DISABLE_MODELS_FETCH",
      "OPENCODE_DISABLE_PROJECT_CONFIG",
    ]);
    for (const key of Object.keys(env).filter((key) => key.startsWith("OPENCODE_DISABLE_"))) {
      expect(env[key]).toBe("1");
    }
    expect(env).not.toHaveProperty("NOLI_OC_KEY");
    expect(env).not.toHaveProperty("BUN_BE_BUN");
    expect(Object.values(env)).not.toContain(KEY);
    expect(env).toMatchObject({
      PATH: "/usr/bin",
      HOME: HOME.home,
      XDG_CONFIG_HOME: HOME.config,
      XDG_DATA_HOME: HOME.data,
      XDG_STATE_HOME: HOME.state,
      XDG_CACHE_HOME: HOME.cache,
    });
  });

  it.effect("gives each instance its own home under the state directory", () =>
    Effect.gen(function* () {
      const path = yield* Path.Path;
      const work = opencodeManagedHome(path, "/state", ProviderInstanceId.make("oc-work"));
      const home = opencodeManagedHome(path, "/state", ProviderInstanceId.make("oc-home"));
      expect(work).toEqual(HOME);
      for (const key of ["home", "config", "data", "state", "cache"] as const) {
        expect(home[key]).not.toBe(work[key]);
      }
    }).pipe(Effect.provide(NodeServices.layer)),
  );
});
