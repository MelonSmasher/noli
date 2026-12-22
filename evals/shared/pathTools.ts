/**
 * Evals run on a developer's machine against the CLIs on its PATH. The product resolves them only
 * from managed releases; these stand-ins let the eval runners keep using the developer's own.
 */
// oxlint-disable effecttsgo/node-builtin-import
import * as NodeOS from "node:os";
import * as NodePath from "node:path";
import * as Effect from "effect/Effect";
import * as Layer from "effect/Layer";

import * as ManagedToolStore from "../../apps/server/src/managedTools/ManagedToolStore.ts";

/** `NOLI_EVAL_CODEX` names the codex executable; otherwise `codex` from PATH. */
export const evalCodexBinary = process.env.NOLI_EVAL_CODEX?.trim() || "codex";

/** The developer's own Codex home and sign-in: `CODEX_HOME`, otherwise `~/.codex`. */
export const evalCodexHome = process.env.CODEX_HOME?.trim() || "~/.codex";

/** `NOLI_EVAL_CLAUDE` names the claude executable; otherwise `claude` from PATH. */
export const evalClaudeBinary = process.env.NOLI_EVAL_CLAUDE?.trim() || "claude";

/** The developer's own Claude home and sign-in: `CLAUDE_CONFIG_DIR`, otherwise `~/.claude`. */
export const evalClaudeHome =
  process.env.CLAUDE_CONFIG_DIR?.trim() || NodePath.join(NodeOS.homedir(), ".claude");

/** Leases every tool by its bare name, so it runs from PATH. */
export const pathManagedToolStore = Layer.mock(ManagedToolStore.ManagedToolStore)({
  currentDirectory: () => "",
  lease: (tool) =>
    Effect.succeed({
      release: {
        tool,
        version: "path",
        release: "path",
        source: "path",
        url: "",
        digest: "",
        offerId: "",
        executable: tool,
        sha256: "",
      },
      directory: "",
      executablePath: tool,
    }),
});
