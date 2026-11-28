// Single-source guard: Mesh Core is consumed only as the verified release pinned in
// mesh-core.lock.json. Go mesh changes land in noli-mesh-core, never in a second copy here.
import { existsSync, readFileSync } from "node:fs";
import { basename, resolve } from "node:path";

/** Files allowed to invoke the Go toolchain. None of them may build or substitute a product helper. */
const goToolchainCallers: Readonly<Record<string, string>> = {
  "app/scripts/smoke-context.py": "compiles the canonical Mesh test fixture from the lock-pinned Core source in a scratch directory",
  "app/scripts/check-mesh-source.test.ts": "guard regression fixtures",
  "vendor/btls-sys/build/main.rs": "records the Go version that enumerated vendored BoringSSL's prefixed symbols",
  "vendor/btls-sys/build/prefix.rs": "runs vendored BoringSSL's util/read_symbols.go offline to prefix its symbols",
};
const goModuleFiles: Readonly<Record<string, true>> = { "go.mod": true, "go.sum": true, "go.work": true, "go.work.sum": true };
/** The one vendored tree whose own Go sources and modules ship with it: BoringSSL inside btls-sys. */
const vendoredGoTree = "vendor/btls-sys/deps/boringssl/";
// Build scripts, packagers, CI and Rust build code; prose is not scanned.
const scannedFile = /(?:\.(?:ts|mts|cts|js|mjs|cjs|py|sh|bash|zsh|rs|toml|ya?ml)|(?:^|\/)(?:package\.json|Makefile|justfile|Dockerfile|Containerfile))$/;
const goInvocations = [
  // Shell form: a Go subcommand in script or CI lines (build, run, test -c, ...).
  /(?:^|[\s;&|(`$"'])go\s+(?:build|install|run|generate|test|vet|mod|work|get|tool)\b/m,
  // Argument-vector form: a quoted Go executable opening a spawn/exec argument list.
  /[[(,]\s*["'`]go["'`]\s*[,)\]]/,
];

/**
 * Returns one failure per offending repository path. `read` returns a file's text,
 * or undefined when a listed path no longer exists in the working tree.
 */
export function checkMeshSource(paths: Iterable<string>, read: (path: string) => string | undefined): string[] {
  const failures: string[] = [];
  for (const path of [...new Set(paths)].sort()) {
    if (path === "mesh" || path.startsWith("mesh/")) {
      failures.push(`${path}: the in-repo Mesh Go copy was removed; change noli-mesh-core and bump mesh-core.lock.json`);
      continue;
    }
    const name = basename(path);
    if ((name.endsWith(".go") || Object.hasOwn(goModuleFiles, name)) && !path.startsWith(vendoredGoTree)) {
      failures.push(`${path}: Go sources and modules belong in noli-mesh-core; Noli consumes pinned helper artifacts`);
      continue;
    }
    if (!scannedFile.test(path) || Object.hasOwn(goToolchainCallers, path)) continue;
    const source = read(path);
    if (source !== undefined && goInvocations.some(pattern => pattern.test(source))) {
      failures.push(`${path}: invokes the Go toolchain; product Mesh helpers come only from the verified mesh-core.lock.json release`);
    }
  }
  return failures;
}

/** Tracked plus untracked, non-ignored files: what a commit could add. */
export function repositoryFiles(root: string): string[] {
  const listed = Bun.spawnSync(["git", "ls-files", "-z", "--cached", "--others", "--exclude-standard"], { cwd: root, stdout: "pipe", stderr: "pipe" });
  if (listed.exitCode !== 0) throw new Error(`git ls-files failed in ${root}: ${listed.stderr.toString().trim()}`);
  return listed.stdout.toString().split("\0").filter(Boolean);
}

if (import.meta.main) {
  const root = resolve(process.argv[2] ?? resolve(import.meta.dir, "../.."));
  const failures = checkMeshSource(repositoryFiles(root), path => {
    const file = resolve(root, path);
    return existsSync(file) ? readFileSync(file, "utf8") : undefined;
  });
  if (failures.length) {
    console.error(failures.join("\n"));
    process.exit(1);
  }
  console.log("Mesh single-source checks passed");
}
