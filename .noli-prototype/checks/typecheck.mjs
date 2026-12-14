// Typechecks every workspace package that has a tsconfig, each on its own, and fails on any error
// or if no package is found. Upstream v0.1.16 dropped the per-package `typecheck` tasks, so
// `vp run -r typecheck` would pass by running nothing. Used by promote.mjs and the next/* workflows.
import { execFileSync, spawnSync } from "node:child_process";
import * as fs from "node:fs";
import * as path from "node:path";

const root = path.resolve(import.meta.dirname, "../..");
const packages = JSON.parse(
  execFileSync("pnpm", ["-r", "ls", "--json", "--depth=-1"], { cwd: root, encoding: "utf8" }),
)
  .map((entry) => entry.path)
  .filter((dir) => dir !== root && fs.existsSync(path.join(dir, "tsconfig.json")));

if (packages.length === 0) {
  console.error("typecheck: no workspace package with a tsconfig.json found");
  process.exit(1);
}

const compiler = path.join(root, "node_modules/.bin/effect-tsgo");
let failed = 0;
for (const dir of packages) {
  const name = path.relative(root, dir);
  const result = spawnSync(compiler, ["tsrs", "--noEmit"], { cwd: dir, encoding: "utf8" });
  const output = `${result.stdout ?? ""}${result.stderr ?? ""}`;
  const errors = output.match(/error TS\d+/g)?.length ?? 0;
  const ok = result.status === 0 && errors === 0;
  console.log(`${ok ? "ok  " : "FAIL"} ${name}${errors > 0 ? ` (${errors} errors)` : ""}`);
  if (!ok) {
    failed += 1;
    process.stdout.write(output);
  }
}
console.log(`typecheck: ${packages.length - failed}/${packages.length} packages clean`);
process.exit(failed === 0 ? 0 : 1);
