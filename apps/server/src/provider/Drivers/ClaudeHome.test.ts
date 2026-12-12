import * as NodeServices from "@effect/platform-node/NodeServices";
import { describe, expect, it } from "@effect/vitest";
import * as Effect from "effect/Effect";
import * as FileSystem from "effect/FileSystem";
import * as Path from "effect/Path";

import {
  claudeLaunchAccess,
  decodeClaudeCredential,
  makeClaudeCapabilitiesCacheKey,
  makeClaudeContinuationGroupKey,
  makeClaudeEnvironment,
  mergeClaudeProcessEnvironment,
  removeSharedClaudeCredentials,
  withClaudeLaunchAccess,
} from "./ClaudeHome.ts";
import { claudeManagedHome } from "../managedHomes.ts";

it.layer(NodeServices.layer)("ClaudeHome", (it) => {
  describe("Claude home", () => {
    it.effect("is one home under the state dir, whatever the host's CLAUDE_CONFIG_DIR says", () =>
      Effect.gen(function* () {
        const fileSystem = yield* FileSystem.FileSystem;
        const path = yield* Path.Path;
        const stateDir = yield* fileSystem.makeTempDirectoryScoped({
          prefix: "noli-claude-state-",
        });
        const homePath = claudeManagedHome(path, stateDir);
        expect(homePath).toBe(path.join(stateDir, "providers", "claude", "home"));

        const environment = makeClaudeEnvironment(
          { homePath },
          { CLAUDE_CONFIG_DIR: "/home/user/.claude", KEEP: "1" },
        );
        expect(environment).toEqual({ CLAUDE_CONFIG_DIR: homePath, KEEP: "1" });
        expect(makeClaudeCapabilitiesCacheKey({ binaryPath: "claude", homePath })).toBe(
          `claude\0${homePath}\0`,
        );
      }),
    );

    it.effect("gives every Claude account the same continuation key", () =>
      Effect.gen(function* () {
        const fileSystem = yield* FileSystem.FileSystem;
        const path = yield* Path.Path;
        const stateDir = yield* fileSystem.makeTempDirectoryScoped({
          prefix: "noli-claude-state-",
        });
        const homePath = claudeManagedHome(path, stateDir);
        yield* fileSystem.makeDirectory(homePath, { recursive: true });
        const canonical = yield* fileSystem.realPath(homePath);
        // Instances never carry their own home, so their keys cannot differ.
        expect(yield* makeClaudeContinuationGroupKey({ homePath })).toBe(
          `claude:home:${canonical}`,
        );
      }),
    );
  });

  it.effect(
    "drops the launching Claude session and Electron's run-as-Node flag, sets the quiet defaults, and labels processes noli-code unless the home's settings override it",
    () =>
      Effect.gen(function* () {
        const fileSystem = yield* FileSystem.FileSystem;
        const path = yield* Path.Path;
        const homePath = yield* fileSystem.makeTempDirectoryScoped({ prefix: "noli-claude-home-" });
        const host = {
          CLAUDE_CODE_ENTRYPOINT: "claude-desktop",
          CLAUDECODE: "1",
          CLAUDE_CODE_SESSION_ID: "host-session",
          CLAUDE_CODE_MESSAGING_SOCKET: "/tmp/host-claude.sock",
          CLAUDE_EFFORT: "high",
          ELECTRON_RUN_AS_NODE: "1",
          DISABLE_TELEMETRY: "0",
          KEEP: "1",
        };

        expect(yield* mergeClaudeProcessEnvironment({ homePath, enabled: true }, host)).toEqual({
          DISABLE_AUTOUPDATER: "1",
          DISABLE_TELEMETRY: "1",
          DISABLE_ERROR_REPORTING: "1",
          CLAUDE_CODE_DISABLE_NONESSENTIAL_TRAFFIC: "1",
          CLAUDE_CODE_MAX_RETRIES: "0",
          CLAUDE_CODE_ENTRYPOINT: "noli-code",
          KEEP: "1",
        });

        yield* fileSystem.writeFileString(
          path.join(homePath, "settings.json"),
          JSON.stringify({ env: { CLAUDE_CODE_ENTRYPOINT: "custom" } }),
        );
        expect(
          (yield* mergeClaudeProcessEnvironment({ homePath, enabled: true }, host))
            .CLAUDE_CODE_ENTRYPOINT,
        ).toBe("custom");
        expect(
          (yield* mergeClaudeProcessEnvironment({ homePath, enabled: false }, host))
            .CLAUDE_CODE_ENTRYPOINT,
        ).toBe("noli-code");
      }),
  );

  it.effect("puts an API-key account's key in place of whatever key the host carried", () =>
    Effect.gen(function* () {
      const fileSystem = yield* FileSystem.FileSystem;
      const homePath = yield* fileSystem.makeTempDirectoryScoped({ prefix: "noli-claude-home-" });
      const host = { ANTHROPIC_API_KEY: "sk-ant-host", ANTHROPIC_BASE_URL: "https://proxy.test" };

      const keyed = yield* mergeClaudeProcessEnvironment(
        { homePath, enabled: true },
        host,
        "sk-ant-account",
      );
      expect(keyed.ANTHROPIC_API_KEY).toBe("sk-ant-account");
      expect(keyed.ANTHROPIC_BASE_URL).toBeUndefined();

      const signedIn = yield* mergeClaudeProcessEnvironment({ homePath, enabled: true }, host);
      expect(signedIn.ANTHROPIC_API_KEY).toBeUndefined();
    }),
  );

  it.effect(
    "launches a subscription account with the vault's access token only, and keeps no sign-in in the shared home",
    () =>
      Effect.gen(function* () {
        const fileSystem = yield* FileSystem.FileSystem;
        const path = yield* Path.Path;
        const homePath = yield* fileSystem.makeTempDirectoryScoped({ prefix: "noli-claude-home-" });
        // A host that runs inside some other Claude session carries its token; the scrub drops it.
        const host = { CLAUDE_CODE_OAUTH_TOKEN: "host-token", KEEP: "1" };
        const vaultBytes = new TextEncoder().encode(
          JSON.stringify({
            format: "claude-code",
            data: {
              claudeAiOauth: {
                accessToken: "access-1",
                refreshToken: "refresh-1",
                expiresAt: 4102444800000,
                scopes: ["user:inference", "user:profile"],
                subscriptionType: "max",
                rateLimitTier: "default_claude_max_20x",
              },
            },
            account: {
              organizationUuid: "11111111-2222-4333-8444-555555555555",
              accountUuid: "66666666-7777-4888-9999-aaaaaaaaaaaa",
            },
          }),
        );
        const credential = decodeClaudeCredential(vaultBytes);
        expect(credential).toBeDefined();
        const access = claudeLaunchAccess(credential!);
        const environment = withClaudeLaunchAccess(
          makeClaudeEnvironment(
            { homePath },
            yield* mergeClaudeProcessEnvironment({ homePath, enabled: true }, host),
          ),
          access,
        );
        expect(environment).toMatchObject({
          CLAUDE_CONFIG_DIR: homePath,
          CLAUDE_CODE_OAUTH_TOKEN: "access-1",
          CLAUDE_CODE_OAUTH_SCOPES: "user:inference user:profile",
          CLAUDE_CODE_SUBSCRIPTION_TYPE: "max",
          CLAUDE_CODE_RATE_LIMIT_TIER: "default_claude_max_20x",
          CLAUDE_CODE_ORGANIZATION_UUID: "11111111-2222-4333-8444-555555555555",
          CLAUDE_CODE_ACCOUNT_UUID: "66666666-7777-4888-9999-aaaaaaaaaaaa",
          KEEP: "1",
        });
        expect(JSON.stringify(environment)).not.toContain("refresh-1");
        expect(access.revision).toBe("access-1");

        // A sign-in file left in the shared home belongs to no account; it goes.
        yield* fileSystem.writeFileString(path.join(homePath, ".credentials.json"), "{}");
        yield* removeSharedClaudeCredentials(homePath);
        expect(yield* fileSystem.exists(path.join(homePath, ".credentials.json"))).toBe(false);

        // A record that is not Claude Code's export launches nothing.
        expect(decodeClaudeCredential(new TextEncoder().encode('{"format":"codex"}'))).toBe(
          undefined,
        );
      }),
  );
});
