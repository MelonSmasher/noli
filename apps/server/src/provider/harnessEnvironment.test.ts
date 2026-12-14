import * as NodeServices from "@effect/platform-node/NodeServices";
import { expect, it } from "@effect/vitest";
import * as Effect from "effect/Effect";

import { buildAntigravityAcpSpawnInput } from "./antigravityAuthSupport.ts";
import { codexAppServerEnvironment } from "./CodexProvider.ts";
import { mergeClaudeProcessEnvironment } from "./Drivers/ClaudeHome.ts";

const HOST = {
  PATH: "/usr/bin",
  DBUS_SESSION_BUS_ADDRESS: "unix:path=/run/user/1000/bus",
  GH_TOKEN: "gh",
  GITHUB_TOKEN: "github",
  AWS_PROFILE: "work",
  ANTHROPIC_API_KEY: "anthropic-key",
  ANTHROPIC_AUTH_TOKEN: "anthropic-token",
  ANTHROPIC_BASE_URL: "https://proxy.example.test",
  CLAUDE_CODE_USE_BEDROCK: "1",
  CLAUDE_CODE_USE_VERTEX: "1",
  CLAUDE_CODE_OAUTH_TOKEN: "ambient-oauth",
  CLAUDECODE: "1",
  OPENAI_API_KEY: "openai-key",
  OPENAI_BASE_URL: "https://openai-proxy.example.test",
  CODEX_HOME: "/home/user/.codex",
  ACCESS_TOKEN: "access",
  GEMINI_API_KEY: "gemini-key",
  GOOGLE_API_KEY: "google-key",
  GOOGLE_APPLICATION_CREDENTIALS: "/home/user/adc.json",
};

const ANTHROPIC = [
  "ANTHROPIC_API_KEY",
  "ANTHROPIC_AUTH_TOKEN",
  "ANTHROPIC_BASE_URL",
  "CLAUDE_CODE_USE_BEDROCK",
  "CLAUDE_CODE_USE_VERTEX",
  "CLAUDE_CODE_OAUTH_TOKEN",
  "CLAUDECODE",
];
const OPENAI = ["OPENAI_API_KEY", "OPENAI_BASE_URL", "CODEX_HOME", "ACCESS_TOKEN"];
const GOOGLE = ["GEMINI_API_KEY", "GOOGLE_API_KEY", "GOOGLE_APPLICATION_CREDENTIALS"];
const SHARED = ["PATH", "DBUS_SESSION_BUS_ADDRESS", "GH_TOKEN", "GITHUB_TOKEN", "AWS_PROFILE"];

const expectScrubbed = (
  environment: Readonly<Record<string, unknown>>,
  own: ReadonlyArray<string>,
  others: ReadonlyArray<string>,
) => {
  for (const name of own) expect(environment).not.toHaveProperty(name);
  for (const name of [...others, ...SHARED]) {
    expect(environment[name]).toBe(HOST[name as keyof typeof HOST]);
  }
};

it.layer(NodeServices.layer)("harness launch environments", (it) => {
  it.effect("Claude drops Anthropic and Claude variables and keeps other vendors'", () =>
    Effect.gen(function* () {
      const environment = yield* mergeClaudeProcessEnvironment(
        { homePath: "/state/providers/claude/home", enabled: false },
        HOST,
      );
      expectScrubbed(environment, ANTHROPIC, [...OPENAI, ...GOOGLE]);
      expect(environment.CLAUDE_CODE_ENTRYPOINT).toBe("noli-code");
    }),
  );

  it("Codex drops OpenAI and Codex variables and keeps other vendors'", () => {
    const environment = codexAppServerEnvironment(HOST);
    expectScrubbed(environment, OPENAI, [...ANTHROPIC, ...GOOGLE]);
    expect(environment.CODEX_INTERNAL_ORIGINATOR_OVERRIDE).toBeDefined();
  });

  it("Antigravity drops Gemini and Google sign-in variables and keeps other vendors'", () => {
    const { env } = buildAntigravityAcpSpawnInput({
      installation: { executablePath: "/tools/antigravity" },
      profile: {
        platform: "linux",
        geminiHome: "/state/providers/antigravity/profile",
        acpDirectory: "/state/providers/antigravity/profile/antigravity-acp",
        tokenPath: "/state/providers/antigravity/profile/antigravity-acp/acp_token.json",
        browserCommand: "'node' '-e' 'helper'",
      },
      cwd: "/project",
      baseEnv: HOST,
    });
    expectScrubbed(env ?? {}, GOOGLE, [...ANTHROPIC, ...OPENAI]);
  });
});
