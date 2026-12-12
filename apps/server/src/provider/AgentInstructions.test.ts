import * as NodeServices from "@effect/platform-node/NodeServices";
import { expect, it } from "@effect/vitest";
import { ProviderInstanceId } from "@noli/contracts";
import * as Effect from "effect/Effect";
import * as FileSystem from "effect/FileSystem";
import * as Path from "effect/Path";

import { renderAgentInstructions } from "./AgentInstructions.ts";
import { materializeCodexShadowHome, resolveCodexHomeLayout } from "./Drivers/CodexHomeLayout.ts";

it.layer(NodeServices.layer)("agent instructions", (it) => {
  it.effect("render into every managed home, follow edits and disappear when cleared", () =>
    Effect.gen(function* () {
      const fs = yield* FileSystem.FileSystem;
      const path = yield* Path.Path;
      const stateDir = yield* fs.makeTempDirectoryScoped({ prefix: "noli-agent-instructions-" });
      const profile = path.join(stateDir, "providers", "antigravity", "profile-key");
      yield* fs.makeDirectory(profile, { recursive: true });
      const files = [
        path.join(stateDir, "providers", "claude", "home", "CLAUDE.md"),
        path.join(stateDir, "providers", "codex", "home", "AGENTS.md"),
        path.join(profile, "config", "GEMINI.md"),
      ];
      const read = Effect.forEach(files, (file) =>
        fs.readFileString(file).pipe(Effect.orElseSucceed(() => null)),
      );

      yield* renderAgentInstructions(stateDir, "Use pnpm.");
      expect(yield* read).toEqual(["Use pnpm.\n", "Use pnpm.\n", "Use pnpm.\n"]);

      // Each Codex account's shadow home links the shared AGENTS.md.
      const layout = yield* resolveCodexHomeLayout(stateDir, ProviderInstanceId.make("codex"));
      yield* materializeCodexShadowHome(layout);
      const shadowFile = path.join(layout.effectiveHomePath, "AGENTS.md");
      expect(yield* fs.readFileString(shadowFile)).toBe("Use pnpm.\n");

      yield* renderAgentInstructions(stateDir, "Use pnpm.\nRun the tests.");
      expect(yield* read).toEqual(Array(3).fill("Use pnpm.\nRun the tests.\n"));
      expect(yield* fs.readFileString(shadowFile)).toBe("Use pnpm.\nRun the tests.\n");

      yield* renderAgentInstructions(stateDir, "");
      expect(yield* read).toEqual([null, null, null]);
    }),
  );
});
