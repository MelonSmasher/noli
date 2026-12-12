import { assert, describe, it } from "@effect/vitest";

import {
  addedKeys,
  classifyConflict,
  dependencyChanges,
  forkShape,
  harnessOf,
  isNewMigration,
  isStableTag,
  newestNightly,
  parseConventionalTitle,
  parseLog,
  protocolChange,
  securityBoundaryOf,
  urlHosts,
} from "./upstream.ts";

describe("parseConventionalTitle", () => {
  it("reads type, scopes, breaking mark and subject", () => {
    assert.deepStrictEqual(parseConventionalTitle("feat(web,server)!: pop-out windows (#51000)"), {
      type: "feat",
      scopes: ["web", "server"],
      breaking: true,
      subject: "pop-out windows (#51000)",
    });
    assert.deepStrictEqual(parseConventionalTitle("Fix: lower-cased"), {
      type: "fix",
      scopes: [],
      breaking: false,
      subject: "lower-cased",
    });
  });

  it("files a title that is not conventional under other", () => {
    assert.strictEqual(parseConventionalTitle("Merge branch 'main'").type, "other");
    assert.strictEqual(parseConventionalTitle("fix something quickly").type, "other");
  });
});

describe("boundaries and areas", () => {
  it("matches the security boundaries of section 6 and nothing beside them", () => {
    assert.strictEqual(
      securityBoundaryOf("apps/server/src/auth/EnvironmentAuth.ts"),
      "Sessions, scopes, pairing",
    );
    assert.strictEqual(
      securityBoundaryOf("packages/client-runtime/src/authorization.ts"),
      "Sessions, scopes, pairing",
    );
    assert.strictEqual(
      securityBoundaryOf("apps/desktop/src/preload.ts"),
      "Desktop IPC, preload, protocol handler",
    );
    assert.strictEqual(
      securityBoundaryOf("apps/desktop/src/ipc/methods/x.ts"),
      "Desktop IPC, preload, protocol handler",
    );
    assert.strictEqual(
      securityBoundaryOf("apps/server/src/ws.ts"),
      "The server's HTTP and WebSocket entry",
    );
    assert.strictEqual(securityBoundaryOf("apps/server/src/mcp/McpHttpServer.ts"), "MCP");
    assert.strictEqual(securityBoundaryOf("apps/server/src/wsRpc.ts"), undefined);
    assert.strictEqual(securityBoundaryOf("apps/server/src/authority.ts"), undefined);
    assert.strictEqual(securityBoundaryOf("apps/desktop/src/preload.test.ts"), undefined);
  });

  it("names the harness a path belongs to", () => {
    assert.strictEqual(harnessOf("apps/server/src/provider/Drivers/ClaudeDriver.ts"), "Claude");
    assert.strictEqual(harnessOf("apps/server/src/provider/Drivers/claudeUsage.ts"), "Claude");
    assert.strictEqual(
      harnessOf("apps/server/src/orchestration-v2/Adapters/CodexAdapterV2.ts"),
      "Codex",
    );
    assert.strictEqual(harnessOf("packages/effect-codex-app-server/src/x.ts"), "Codex");
    assert.strictEqual(harnessOf("packages/provider-acp/src/server/adapter.ts"), "Antigravity");
    assert.strictEqual(harnessOf("apps/server/src/provider/Drivers/CursorDriver.ts"), undefined);
  });

  it("counts an added migration, not a changed one or its test", () => {
    const dir = "apps/server/src/persistence/Migrations";
    assert.isTrue(isNewMigration("A", `${dir}/134_AddThing.ts`));
    assert.isFalse(isNewMigration("M", `${dir}/134_AddThing.ts`));
    assert.isFalse(isNewMigration("A", `${dir}/134_AddThing.test.ts`));
  });
});

describe("classifyConflict", () => {
  const conflict = (path: string, forkAdded: number, forkRemoved: number, upstream = true) =>
    classifyConflict({ path, fork: true, upstream, forkAdded, forkRemoved });

  it("tells a cut and a trim from an addition", () => {
    assert.strictEqual(forkShape(0, 12), "cut");
    assert.strictEqual(forkShape(3, 40), "trim");
    assert.strictEqual(forkShape(6, 40), "addition");
    assert.strictEqual(forkShape(4, 4), "addition");
    assert.strictEqual(forkShape(0, 0), "unchanged");
  });

  it("takes upstream's whole test file when the fork only trimmed it", () => {
    assert.deepStrictEqual(conflict("apps/web/src/a.test.tsx", 2, 30), {
      path: "apps/web/src/a.test.tsx",
      kind: "test",
      forkShape: "trim",
      upstreamDeleted: false,
      forkDeleted: false,
      resolution: "take-upstream",
    });
    assert.strictEqual(conflict("apps/web/src/a.test.ts", 0, 9, false).resolution, "take-upstream");
    assert.strictEqual(conflict("apps/web/src/a.test.ts", 20, 9).resolution, "manual");
  });

  it("always takes upstream's lockfile and leaves every other conflict for a person", () => {
    assert.strictEqual(conflict("pnpm-lock.yaml", 40, 3).resolution, "take-upstream");
    assert.strictEqual(conflict("pnpm-lock.yaml", 40, 3).kind, "lockfile");
    const content = conflict("apps/server/src/server.ts", 0, 50);
    assert.strictEqual(content.kind, "content");
    assert.strictEqual(content.forkShape, "cut");
    assert.strictEqual(content.resolution, "manual");
    assert.strictEqual(conflict("apps/server/src/x.ts", 1, 5, false).kind, "deleted-by-upstream");
  });

  it("names a file the fork deleted and upstream changed, and a binary file", () => {
    const deleted = classifyConflict({
      path: "apps/server/src/y.test.ts",
      fork: false,
      upstream: true,
      forkAdded: 0,
      forkRemoved: 80,
    });
    assert.strictEqual(deleted.kind, "test");
    assert.strictEqual(deleted.resolution, "manual");
    const binary = classifyConflict({
      path: "apps/web/public/icon.png",
      fork: true,
      upstream: true,
      forkAdded: undefined,
      forkRemoved: undefined,
    });
    assert.strictEqual(binary.forkShape, "binary");
    assert.strictEqual(binary.kind, "content");
  });
});

describe("release facts", () => {
  it("detects a change of the protocol version constant", () => {
    const at = (version: number) =>
      `export const ORCHESTRATION_PROTOCOL_VERSION = ${version};\nexport const OTHER = 1;\n`;
    assert.deepStrictEqual(protocolChange(at(2), at(2)), { before: 2, after: 2, changed: false });
    assert.deepStrictEqual(protocolChange(at(2), at(3)), { before: 2, after: 3, changed: true });
    assert.deepStrictEqual(protocolChange(at(2), undefined), {
      before: 2,
      after: undefined,
      changed: true,
    });
  });

  it("lists settings keys a release adds", () => {
    const before = "export const S = Schema.Struct({\n  theme: Schema.String,\n});\n";
    const after =
      "export const S = Schema.Struct({\n  theme: Schema.String,\n  voiceInput: Schema.optional(Schema.Boolean),\n  readonly popOut?: boolean;\n});\n";
    assert.deepStrictEqual(addedKeys(before, after), ["popOut", "voiceInput"]);
  });

  it("diffs package.json dependencies by section", () => {
    const before = JSON.stringify({ dependencies: { a: "1.0.0", b: "2.0.0" } });
    const after = JSON.stringify({
      dependencies: { a: "1.1.0" },
      devDependencies: { c: "3.0.0" },
    });
    assert.deepStrictEqual(dependencyChanges("apps/web/package.json", before, after), [
      {
        file: "apps/web/package.json",
        section: "dependencies",
        name: "a",
        before: "1.0.0",
        after: "1.1.0",
      },
      {
        file: "apps/web/package.json",
        section: "dependencies",
        name: "b",
        before: "2.0.0",
        after: undefined,
      },
      {
        file: "apps/web/package.json",
        section: "devDependencies",
        name: "c",
        before: undefined,
        after: "3.0.0",
      },
    ]);
  });

  it("diffs the workspace catalog and ignores build permissions", () => {
    const before =
      'allowBuilds:\n  esbuild: true\ncatalog:\n  "@effect/vitest": 4.2.0\n  react: 19.3.0\n';
    const after =
      'allowBuilds:\n  esbuild: false\ncatalog:\n  "@effect/vitest": 4.3.0\n  react: 19.3.0 # pinned\n  zod: ^4.0.0\n';
    assert.deepStrictEqual(
      dependencyChanges("pnpm-workspace.yaml", before, after).map(
        (change) => `${change.section} ${change.name} ${change.before} ${change.after}`,
      ),
      ["catalog @effect/vitest 4.2.0 4.3.0", "catalog zod undefined ^4.0.0"],
    );
  });

  it("finds the hosts URLs name", () => {
    assert.deepStrictEqual(
      urlHosts('fetch("https://API.example.com/v1") and http://localhost:3000/x.'),
      ["api.example.com", "localhost"],
    );
  });

  it("parses git log records with their paths", () => {
    const log =
      "\x1eabc\x1ffeat(web): x\n\nA\tapps/web/a.ts\nM\tapps/web/b.ts\n\x1edef\x1ffix: y\n\nD\tc.ts\n";
    assert.deepStrictEqual(parseLog(log), [
      {
        sha: "abc",
        title: "feat(web): x",
        files: [
          { status: "A", path: "apps/web/a.ts" },
          { status: "M", path: "apps/web/b.ts" },
        ],
      },
      { sha: "def", title: "fix: y", files: [{ status: "D", path: "c.ts" }] },
    ]);
  });

  it("orders nightlies by date and build, and knows a stable tag", () => {
    assert.strictEqual(
      newestNightly([
        "v0.1.16-nightly.20261211.6081",
        "v0.1.16-nightly.20261211.6068",
        "v0.1.15",
        "v0.1.16-nightly.20261210.9999",
      ]),
      "v0.1.16-nightly.20261211.6081",
    );
    assert.isTrue(isStableTag("v0.1.16"));
    assert.isFalse(isStableTag("v0.1.16-nightly.20261211.6081"));
    assert.isFalse(isStableTag("0.1.16"));
  });
});
