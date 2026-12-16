// oxlint-disable effecttsgo/node-builtin-import -- These tests write real executables and check the environment they see.
import * as NodeFSP from "node:fs/promises";
import * as NodeOS from "node:os";
import * as NodePath from "node:path";

import * as NodeServices from "@effect/platform-node/NodeServices";
import { afterEach, describe, expect, it } from "@effect/vitest";
import * as HostProcess from "@noli/shared/HostProcess";
import * as Effect from "effect/Effect";

import { probeVersion } from "./managedToolProbe.ts";

const roots: Array<string> = [];
afterEach(async () => {
  for (const root of roots.splice(0)) await NodeFSP.rm(root, { recursive: true, force: true });
});

/** A `--version` that also fails unless its environment is the cleared, isolated one. */
async function tool(body: string) {
  // macOS keeps the temp folder behind a symlink, and the shell reports its physical $PWD.
  const root = await NodeFSP.realpath(
    await NodeFSP.mkdtemp(NodePath.join(NodeOS.tmpdir(), "noli-managed-probe-")),
  );
  roots.push(root);
  const executable = NodePath.join(root, "tool");
  await NodeFSP.writeFile(
    executable,
    [
      "#!/bin/sh",
      '[ "$1" = --version ] || exit 7',
      // Vitest sets VITEST in the runner; an inherited environment would fail here.
      '[ -z "$VITEST$OPENAI_API_KEY$ANTHROPIC_API_KEY" ] || exit 8',
      '[ "$HOME" = "$CODEX_HOME" ] && [ "$HOME" = "$CLAUDE_CONFIG_DIR" ] || exit 9',
      '[ "$HOME" = "$PWD" ] || exit 10',
      body,
      "",
    ].join("\n"),
    { mode: 0o700 },
  );
  return { executable, home: NodePath.join(root, "smoke-home") };
}

// The fixtures are POSIX shell executables.
describe.skipIf(HostProcess.Platform.defaultValue() === "win32")("probeVersion", () => {
  it.live("accepts the exact output from an isolated home with a cleared environment", () =>
    Effect.gen(function* () {
      const { executable, home } = yield* Effect.promise(() =>
        tool("printf '%s\\n' 'codex-cli 1.2.3'"),
      );
      yield* probeVersion({ executable, home, expected: "codex-cli 1.2.3" });
      expect((yield* Effect.promise(() => NodeFSP.stat(home))).mode & 0o777).toBe(0o700);
    }).pipe(Effect.provide(NodeServices.layer)),
  );

  it.live("refuses other output, a failed exit and output over 4 KiB", () =>
    Effect.gen(function* () {
      const cases = [
        ["printf '%s\\n' 'codex-cli 1.2.3 (beta)'", "mismatch"],
        ["printf '%s\\n' 'codex-cli 1.2.3'; exit 3", "exit"],
        ["i=0; while [ $i -lt 5000 ]; do printf x; i=$((i + 1)); done", "output_limit"],
      ] as const;
      for (const [body, reason] of cases) {
        const { executable, home } = yield* Effect.promise(() => tool(body));
        const error = yield* probeVersion({ executable, home, expected: "codex-cli 1.2.3" }).pipe(
          Effect.flip,
        );
        expect(error.reason).toBe(reason);
      }
    }).pipe(Effect.provide(NodeServices.layer)),
  );
});
