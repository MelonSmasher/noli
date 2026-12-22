/**
 * One rule for the environment each harness inherits from the host: its own sign-in and endpoint
 * variables go, so it runs on Noli's account. `GH_*`, `GITHUB_*`, D-Bus and `PATH` stay for the
 * user's tools; forge tokens go only for a session bound to a forge account (`scrubForgeTokens`).
 */
export type ScrubbedHarness = "claude" | "codex" | "antigravity";

const HARNESS_VARIABLES: Record<
  ScrubbedHarness,
  { readonly prefixes: ReadonlyArray<string>; readonly names: ReadonlyArray<string> }
> = {
  // `CLAUDECODE` marks a Claude Code session that launched Noli; the rest of its variables are `CLAUDE_*`.
  claude: { prefixes: ["ANTHROPIC_", "CLAUDE_"], names: ["CLAUDECODE"] },
  codex: { prefixes: ["OPENAI_", "CODEX_"], names: ["ACCESS_TOKEN"] },
  antigravity: {
    prefixes: [],
    names: [
      "GEMINI_API_KEY",
      "GOOGLE_API_KEY",
      "GOOGLE_APPLICATION_CREDENTIALS",
      "GOOGLE_CLOUD_PROJECT",
      "GOOGLE_CLOUD_LOCATION",
      "GOOGLE_CLOUD_QUOTA_PROJECT",
      "GOOGLE_GENAI_USE_VERTEXAI",
      "GCLOUD_PROJECT",
      "CLOUDSDK_CORE_PROJECT",
      "AGY_ACP_CCPA_PROJECT",
      "AGY_ACP_ENABLE_OAUTH",
      "GEMINI_HOME",
      "AGY_ACP_FORCE_FILE_STORAGE",
      "AGY_CLI_FORCE_FILE_TOKEN_STORAGE",
      "AGY_CLI_DISABLE_AUTO_UPDATE",
      "BROWSER",
      "PYTHONUNBUFFERED",
      "ELECTRON_RUN_AS_NODE",
      // An inherited pipe whose owner exited makes Electron-as-Node print Crashpad errors to stderr.
      "CHROME_CRASHPAD_PIPE_NAME",
    ],
  },
};

/**
 * The host environment without the harness's own sign-in and endpoint variables. Apply it before
 * adding what Noli sets. Keys compare upper-cased, since Windows treats them case-insensitively.
 */
export function scrubHarnessEnvironment(
  harness: ScrubbedHarness,
  environment: NodeJS.ProcessEnv,
): NodeJS.ProcessEnv {
  const { prefixes, names } = HARNESS_VARIABLES[harness];
  const scrubbed: NodeJS.ProcessEnv = {};
  for (const [key, value] of Object.entries(environment)) {
    const upper = key.toUpperCase();
    if (names.includes(upper) || prefixes.some((prefix) => upper.startsWith(prefix))) continue;
    scrubbed[key] = value;
  }
  return scrubbed;
}

/**
 * The host's tokens each forge client reads ahead of its config file. A session bound to a forge
 * account drops them for that client, so `gh` or `glab` acts as the bound account.
 */
export const FORGE_TOKEN_VARIABLES = {
  gh: ["GH_TOKEN", "GITHUB_TOKEN", "GH_ENTERPRISE_TOKEN", "GITHUB_ENTERPRISE_TOKEN"],
  glab: ["GITLAB_TOKEN", "GL_TOKEN", "GITLAB_ACCESS_TOKEN", "OAUTH_TOKEN"],
} as const;

/** `environment` without the token variables of `tools`, the clients bound to a forge account. */
export function scrubForgeTokens(
  tools: ReadonlyArray<keyof typeof FORGE_TOKEN_VARIABLES>,
  environment: NodeJS.ProcessEnv,
): NodeJS.ProcessEnv {
  const names = new Set<string>(tools.flatMap((tool) => FORGE_TOKEN_VARIABLES[tool]));
  const scrubbed: NodeJS.ProcessEnv = {};
  for (const [key, value] of Object.entries(environment)) {
    if (names.has(key.toUpperCase())) continue;
    scrubbed[key] = value;
  }
  return scrubbed;
}
