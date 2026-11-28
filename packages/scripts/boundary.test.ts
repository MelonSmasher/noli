import { describe, expect, test } from "bun:test";
import { dirname, join } from "node:path";
import { cpSync, mkdtempSync, rmSync, symlinkSync } from "node:fs";
import { tmpdir } from "node:os";
import { fileURLToPath } from "node:url";
import { checkBoundary, packageBoundary, packageDirs, type Violation } from "./boundary";

const presentation = packageDirs.find(dir => dir.endsWith("presentation"))!;
const fixtures = join(presentation, "src/__fixtures__/boundary");

/** Checks one fixture as if it were shipped presentation code. */
function check(name: string): Violation[] {
  return checkBoundary({ ...packageBoundary(presentation), files: [join(fixtures, `${name}.ts`)] });
}

// Each check builds a full TypeScript program; allow for a loaded CI host.
const TIMEOUT = 120_000;

describe("package boundary", () => {
  test("runs the package checker from a checkout path containing spaces", () => {
    const directory = mkdtempSync(join(tmpdir(), "noli boundary "));
    const scripts = dirname(fileURLToPath(import.meta.url));
    try {
      cpSync(scripts, join(directory, "scripts"), { recursive: true });
      for (const packageDir of packageDirs) symlinkSync(packageDir, join(directory, packageDir.endsWith("contracts") ? "contracts" : "presentation"), "dir");
      symlinkSync(join(scripts, "../../node_modules"), join(directory, "node_modules"), "dir");
      const result = Bun.spawnSync([process.execPath, join(directory, "scripts/boundary.ts")], { stdout: "pipe", stderr: "pipe" });
      expect(result.exitCode, result.stderr.toString()).toBe(0);
    } finally { rmSync(directory, { recursive: true, force: true }); }
  }, TIMEOUT);

  test("accepts ES code, declared runtime globals, declared dependencies and type-only optional peers", () => {
    expect(check("clean")).toEqual([]);
  }, TIMEOUT);

  // Negative controls: each fixture is rejected, with the reason named.
  test.each([
    ["imports-svelte", /imports Svelte: "svelte"/],
    ["imports-tauri", /imports Tauri: "@tauri-apps\/api\/core"/],
    ["imports-lib-alias", /SvelteKit alias: "\$lib\/store.svelte"/],
    ["imports-node", /Node built-in: "node:fs"/],
    ["imports-undeclared", /undeclared dependency "highlight.js"/],
    ["imports-peer-at-runtime", /optional peer "@xterm\/xterm" at runtime/],
    // Inline `type` specifiers and empty bindings still emit `import "@xterm/xterm"`.
    ["imports-peer-inline-type", /optional peer "@xterm\/xterm" at runtime/],
    ["imports-peer-empty", /optional peer "@xterm\/xterm" at runtime/],
    ["reexports-peer-inline-type", /optional peer "@xterm\/xterm" at runtime/],
    ["imports-outside", /from outside the package/],
    ["uses-document", /Cannot find name 'document'/],
    ["uses-window", /Cannot find name 'window'/],
    ["uses-timer", /Cannot find name 'setTimeout'/],
    ["uses-fetch", /Cannot find name 'fetch'/],
    ["uses-process", /Cannot find name 'process'/],
    ["top-level-await", /top-level await/],
    ["uses-import-meta", /import\.meta/],
  ])("rejects %s", (name, reason) => {
    const violations = check(name);
    expect(violations.length).toBeGreaterThan(0);
    expect(violations.map(v => v.message).join("\n")).toMatch(reason);
    expect(violations.every(v => v.file.endsWith(`${name}.ts`) && v.line > 0)).toBe(true);
  }, TIMEOUT);

  test("the shipped packages pass", () => {
    for (const dir of packageDirs) expect(checkBoundary(packageBoundary(dir))).toEqual([]);
  }, TIMEOUT);
});
