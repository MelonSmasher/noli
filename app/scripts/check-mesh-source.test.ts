import { afterEach, describe, expect, test } from "bun:test";
import { mkdir, mkdtemp, rm, writeFile } from "node:fs/promises";
import { tmpdir } from "node:os";
import { dirname, resolve } from "node:path";
import { checkMeshSource } from "./check-mesh-source";

function check(files: Record<string, string>): string[] {
  return checkMeshSource(Object.keys(files), path => files[path]);
}

describe("Mesh single-source guard", () => {
  test("accepts the pinned-artifact layout and the pinned-source qualification fixture", () => {
    expect(check({
      "mesh-core.lock.json": "{}",
      "app/scripts/mesh-build.ts": "const target = resolve(repoRoot, \"target/mesh/core\", version);",
      "app/scripts/smoke-context.py": "subprocess.run([\"go\", \"test\", \"-c\", \"./mesh\"], cwd=core)",
      "app/src/lib/mesh/status.ts": "export const kind = \"mesh\";",
      "app/src/lib/tool-presentation.ts": "({rs:\"rust\",go:\"go\",c:\"c\"})",
      ".github/workflows/ci.yml": "steps:\n  - run: go version\n",
      "README.md": "Core contributors run go build ./cmd/noli-mesh in noli-mesh-core.",
    })).toEqual([]);
  });

  test("rejects any reappearing mesh/ tree, Go or not", () => {
    for (const path of ["mesh/x.go", "mesh/go.mod", "mesh/README.md", "mesh"]) {
      const failures = check({ [path]: "" });
      expect(failures).toHaveLength(1);
      expect(failures[0]).toStartWith(`${path}: the in-repo Mesh Go copy was removed`);
    }
  });

  test("rejects Go sources and module files anywhere in the repository", () => {
    for (const path of ["go.mod", "tools/go.sum", "go.work", "go.work.sum", "crates/noli-mesh/tests/fixture.go", "app/scripts/helper.go"]) {
      expect(check({ [path]: "package main" })).toEqual([`${path}: Go sources and modules belong in noli-mesh-core; Noli consumes pinned helper artifacts`]);
    }
  });

  test("accepts only vendored BoringSSL's own Go tree and the btls-sys build steps that drive it", () => {
    expect(check({
      "vendor/btls-sys/deps/boringssl/go.mod": "module boringssl.googlesource.com/boringssl.git",
      "vendor/btls-sys/deps/boringssl/go.sum": "",
      "vendor/btls-sys/deps/boringssl/util/read_symbols.go": "package main",
      "vendor/btls-sys/build/main.rs": "run_command(Command::new(\"go\").arg(\"version\"))?;",
      "vendor/btls-sys/build/prefix.rs": "run_command(Command::new(\"go\").args([\"run\", \"./util/read_symbols.go\"]))",
    })).toEqual([]);
    for (const path of ["vendor/btls-sys/src/helper.go", "vendor/btls-sys/go.mod", "vendor/other/deps/boringssl/x.go", "vendor/btls-sys/deps/boringssl-extra/x.go"]) {
      expect(check({ [path]: "package main" })).toEqual([`${path}: Go sources and modules belong in noli-mesh-core; Noli consumes pinned helper artifacts`]);
    }
    expect(check({ "vendor/btls-sys/build/config.rs": "Command::new(\"go\").arg(\"build\")" })).toEqual([
      "vendor/btls-sys/build/config.rs: invokes the Go toolchain; product Mesh helpers come only from the verified mesh-core.lock.json release",
    ]);
  });

  test("rejects local Go compilation paths in scripts, packagers, CI and Rust build code", () => {
    const callers: Record<string, string> = {
      "app/scripts/mesh-build.ts": "await Bun.spawn([\"go\", \"build\", \"-o\", out, \".\"], { cwd: core });",
      "app/scripts/package-server.ts": "Bun.spawnSync(['go', 'build'])",
      "app/scripts/server-build.mjs": "spawn(`go`, args)",
      "app/scripts/prepare.sh": "cd mesh && go run .",
      "crates/noli-mesh/build.rs": "std::process::Command::new(\"go\").arg(\"build\").status()?;",
      ".github/workflows/ci.yml": "steps:\n  - run: go build -o helper ./cmd/noli-mesh\n",
      "app/scripts/qualify.py": "subprocess.run([\"go\",\"test\",\"-c\"])",
      "app/package.json": "{\"scripts\":{\"mesh\":\"go install ./mesh\"}}",
    };
    expect(check(callers)).toEqual(Object.keys(callers).sort().map(path =>
      `${path}: invokes the Go toolchain; product Mesh helpers come only from the verified mesh-core.lock.json release`));
  });

  test("skips listed paths that are no longer in the working tree", () => {
    expect(checkMeshSource(["app/scripts/removed.ts"], () => undefined)).toEqual([]);
  });
});

describe("Mesh single-source guard CLI", () => {
  const roots: string[] = [];
  afterEach(async () => { for (const root of roots.splice(0)) await rm(root, { recursive: true, force: true }); });

  async function repository(): Promise<string> {
    const root = await mkdtemp(resolve(tmpdir(), "noli-mesh-source-"));
    roots.push(root);
    expect(Bun.spawnSync(["git", "init", "-q"], { cwd: root }).exitCode).toBe(0);
    await put(root, ".gitignore", "/target/\n");
    await put(root, "app/scripts/mesh-build.ts", "export const pinned = true;\n");
    return root;
  }

  async function put(root: string, path: string, content: string) {
    await mkdir(dirname(resolve(root, path)), { recursive: true });
    await writeFile(resolve(root, path), content);
  }

  function run(root: string) {
    const result = Bun.spawnSync(["bun", resolve(import.meta.dir, "check-mesh-source.ts"), root], { stdout: "pipe", stderr: "pipe" });
    return { code: result.exitCode, stdout: result.stdout.toString(), stderr: result.stderr.toString() };
  }

  test("passes a clean tree, then fails once a dummy mesh/foo.go is added and again once it is staged", async () => {
    const root = await repository();
    expect(run(root)).toMatchObject({ code: 0, stdout: "Mesh single-source checks passed\n" });

    await put(root, "mesh/foo.go", "package main\n");
    const untracked = run(root);
    expect(untracked.code).toBe(1);
    expect(untracked.stderr).toContain("mesh/foo.go: the in-repo Mesh Go copy was removed");

    expect(Bun.spawnSync(["git", "add", "mesh/foo.go"], { cwd: root }).exitCode).toBe(0);
    expect(run(root).code).toBe(1);
  });

  test("ignores generated, git-ignored output", async () => {
    const root = await repository();
    await put(root, "target/mesh/core/0.1.0/darwin-arm64/notices/license_test.go", "package x\n");
    expect(run(root).code).toBe(0);
  });

  test("fails closed when the file list cannot be read", async () => {
    const root = await mkdtemp(resolve(tmpdir(), "noli-mesh-source-nogit-"));
    roots.push(root);
    const result = run(root);
    expect(result.code).not.toBe(0);
    expect(result.stderr).toContain("git ls-files failed");
  });
});
