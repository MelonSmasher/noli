/**
 * The launch configuration of one OpenCode instance (spike OC-S1): its config travels in
 * `OPENCODE_CONFIG_CONTENT`, which outranks a project's `opencode.json`, and names the endpoint
 * key only as `{env:NOLI_OC_KEY}`. The caller sets `NOLI_OC_KEY` on the spawned process alone.
 */
import { OPENCODE_MANAGED_ENVIRONMENT } from "../managedTools/managedExecutable.ts";
import type { OpenCodeManagedHome } from "./managedHomes.ts";

/** The variable the generated config reads the endpoint key from. */
export const OPENCODE_KEY_VARIABLE = "NOLI_OC_KEY";

/** An account pinned to one OpenAI-compatible endpoint. */
export interface OpenCodeEndpointAccount {
  readonly id: string;
  readonly label: string;
  readonly api: "openaiCompatible";
  readonly baseUrl: string;
  readonly models: ReadonlyArray<string>;
}

export interface OpenCodeLaunchConfig {
  /** The process environment, without `NOLI_OC_KEY` and without the config itself. */
  readonly env: Record<string, string>;
  /** The value for `OPENCODE_CONFIG_CONTENT`. */
  readonly configContent: string;
}

export const opencodeProviderId = (accountId: string) => `noli-${accountId}`;

export function opencodeLaunchConfig(input: {
  readonly account: OpenCodeEndpointAccount;
  readonly model: string;
  readonly home: OpenCodeManagedHome;
  /** The host environment; its `OPENCODE_*` variables and `BUN_BE_BUN` are dropped. */
  readonly environment: NodeJS.ProcessEnv;
}): OpenCodeLaunchConfig {
  const { account, model, home } = input;
  const provider = opencodeProviderId(account.id);
  const models: Record<string, { readonly name: string }> = {};
  for (const id of [...account.models, model]) models[id] = { name: id };
  const config = {
    $schema: "https://opencode.ai/config.json",
    autoupdate: false,
    share: "disabled",
    enabled_providers: [provider],
    model: `${provider}/${model}`,
    small_model: `${provider}/${model}`,
    provider: {
      [provider]: {
        name: account.label,
        npm: "@ai-sdk/openai-compatible",
        options: { baseURL: account.baseUrl, apiKey: `{env:${OPENCODE_KEY_VARIABLE}}` },
        models,
      },
    },
  };

  const env: Record<string, string> = {};
  for (const [key, value] of Object.entries(input.environment)) {
    const upper = key.toUpperCase();
    // OpenCode ships as a compiled Bun binary; with BUN_BE_BUN set it runs as plain `bun` instead.
    if (
      value === undefined ||
      upper.startsWith("OPENCODE_") ||
      upper === OPENCODE_KEY_VARIABLE ||
      key === "BUN_BE_BUN"
    ) {
      continue;
    }
    env[key] = value;
  }
  Object.assign(env, OPENCODE_MANAGED_ENVIRONMENT, {
    HOME: home.home,
    XDG_CONFIG_HOME: home.config,
    XDG_DATA_HOME: home.data,
    XDG_STATE_HOME: home.state,
    XDG_CACHE_HOME: home.cache,
  });
  return { env, configContent: JSON.stringify(config) };
}
