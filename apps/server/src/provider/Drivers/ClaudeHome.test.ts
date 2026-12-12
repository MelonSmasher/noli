import * as NodeServices from "@effect/platform-node/NodeServices";
import { describe, expect, it } from "@effect/vitest";
import * as Effect from "effect/Effect";
import * as FileSystem from "effect/FileSystem";
import * as Path from "effect/Path";

import {
  makeClaudeCapabilitiesCacheKey,
  makeClaudeContinuationGroupKey,
  makeClaudeEnvironment,
  mergeClaudeProcessEnvironment,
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
});
