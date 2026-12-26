import { assert, describe, it } from "@effect/vitest";

import * as NoliTable from "./lib/rebrand-table.ts";
import { makeRebrand, rebrandPath, rebrandText } from "./rebrand.ts";

describe("rebrandText", () => {
  it.each([
    ["T3 Code updates itself", "Noli updates itself"],
    ['import { x } from "@t3tools/contracts";', 'import { x } from "@noli/contracts";'],
    ["T3CODE_HOME=~/.t3/userdata", "NOLI_HOME=~/.noli/userdata"],
    ["t3code://app/settings", "noli://app/settings"],
    ["https://app.t3.codes/threads/a", "https://app.noli.codes/threads/a"],
    [
      "https://github.com/pingdotgg/t3code/issues/1",
      "https://github.com/melonsmasher/noli/issues/1",
    ],
    ["com.t3tools.t3code", "codes.noli"],
    ["/.well-known/t3/environment", "/.well-known/noli/environment"],
    ["run `t3 serve` in a terminal", "run `noli serve` in a terminal"],
    ["const t3Home = resolveT3Home(hasT3Mcp)", "const noliHome = resolveNoliHome(hasNoliMcp)"],
    ["t3_thread_read and t3-thread://v1", "noli_thread_read and noli-thread://v1"],
    [
      'Context.Service<X>()("t3/persistence/Database")',
      'Context.Service<X>()("noli/persistence/Database")',
    ],
    ["refs/t3/checkpoints", "refs/noli/checkpoints"],
    ["a T3 thread", "a Noli thread"],
    ["Pingdotgg/T3code", "MelonSmasher/Noli"],
    [
      "// oxlint-disable-next-line t3code/no-low-value-comments",
      "// oxlint-disable-next-line noli/no-low-value-comments",
    ],
  ])("renames %s", (input, expected) => {
    assert.strictEqual(rebrandText(input, "apps/server/src/example.ts"), expected);
  });

  it("leaves names that only contain the letters alone", () => {
    for (const text of ["GPT3", "const ut3 = 1;", "T30 and t30", String.raw`"Apples\t3\t"`]) {
      assert.strictEqual(rebrandText(text, "x.ts"), text);
    }
  });

  it("renames a name after an escaped backslash but not after an escape", () => {
    assert.strictEqual(
      rebrandText(String.raw`homeFor("~\\t3-dev"); split("\t3\t")`, "x.ts"),
      String.raw`homeFor("~\\noli-dev"); split("\t3\t")`,
    );
  });

  it("renames a name that follows an escape sequence", () => {
    assert.strictEqual(
      rebrandText(
        String.raw`eval(source + "\nt3McpExtension(pi)"); log("\nt3 install\\nt3")`,
        "x.ts",
      ),
      String.raw`eval(source + "\nnoliMcpExtension(pi)"); log("\nnoli install\\nt3")`,
    );
  });

  it("keeps the thread id in a thread link", () => {
    const link = "[Written](https://app.t3.codes/threads/env-2/t3)";
    assert.strictEqual(
      rebrandText(link, "x.test.ts"),
      "[Written](https://app.noli.codes/threads/env-2/t3)",
    );
  });

  it("renames owners in any case and ids inside URL encoding", () => {
    assert.strictEqual(
      rebrandText('repository: "PingDotGG/T3Code", body: "urn%3At3%3Apairing"', "x.ts"),
      'repository: "MelonSmasher/Noli", body: "urn%3Anoli%3Apairing"',
    );
  });

  it("never rewrites encoded data", () => {
    const integrity =
      "sha512-EuIvU8imMY3c/deOHm9/gEh9VJga8R7jjWiIKfjKHbDXjgMo/O3NDN15H0dLc/aT3Bf/QpY0xinfnv7xpf7Rw==";
    assert.strictEqual(rebrandText(integrity, "pnpm-lock.yaml"), integrity);
  });

  it("keeps the version of a vendored, patched package", () => {
    const spec = '"@pierre/words": "file:deps/pierre-words-0.2.2-t3.4-7c04b7f1.tgz"';
    assert.strictEqual(rebrandText(spec, "apps/web/package.json"), spec);
  });

  it("keeps the host import name compiled into the vendored PTY trampoline", () => {
    const loader = "env: { t3_write_pty: (terminal: number) => terminal },";
    assert.strictEqual(rebrandText(loader, "apps/web/src/terminal/ghostty/runtime.ts"), loader);
  });

  it("keeps a t1, t2, t3 sequence but still renames product names beside it", () => {
    const input = 'const t2 = 2; const t3 = 3; run("t3 serve"); path(".t3/userdata");';
    assert.strictEqual(
      rebrandText(input, "x.test.ts"),
      'const t2 = 2; const t3 = 3; run("noli serve"); path(".noli/userdata");',
    );
  });
});

describe("rebrandPath", () => {
  it("renames path segments the way content is renamed, so imports keep resolving", () => {
    assert.strictEqual(
      rebrandPath("packages/shared/src/t3McpToolPresentation.ts"),
      "packages/shared/src/noliMcpToolPresentation.ts",
    );
    assert.strictEqual(rebrandPath("oxlint-plugin-t3code/index.ts"), "oxlint-plugin-noli/index.ts");
    assert.strictEqual(rebrandPath("scripts/scenarios/t3.ts"), "scripts/scenarios/noli.ts");
    assert.strictEqual(rebrandPath("apps/server/src/mesh/Mesh.ts"), "apps/server/src/mesh/Mesh.ts");
  });
});

describe("another tree's table", () => {
  // The phone app's shape: its rules run first, and a module's licence follows the module.
  const { rebrandText, renamedPath } = makeRebrand({
    ...NoliTable,
    EXTRA_RULES: [
      { pattern: /(?<![A-Za-z0-9])t3lo\.test(?![A-Za-z0-9])/g, replacement: "noli.test" },
      { pattern: /\bcom\.t3tools\.t3code\b/g, replacement: "codes.noli.mobile" },
    ],
    KEPT_PATHS_FOLLOWING_DIRECTORY: [/(^|\/)LICENSE[^/]*$/],
  });

  it("applies its own rules ahead of the shared ones, and the shared ones after", () => {
    assert.strictEqual(
      rebrandText('"com.t3tools.t3code" via t3lo.test in T3 Code', "app.config.ts"),
      '"codes.noli.mobile" via noli.test in Noli',
    );
  });

  it("moves a kept licence with its renamed directory, and keeps its name", () => {
    assert.strictEqual(
      renamedPath("apps/mobile/modules/t3-terminal/LICENSE"),
      "apps/mobile/modules/noli-terminal/LICENSE",
    );
    assert.strictEqual(renamedPath("NOTICE"), "NOTICE");
    assert.strictEqual(renamedPath("patches/t3-fix.patch"), "patches/t3-fix.patch");
  });
});
