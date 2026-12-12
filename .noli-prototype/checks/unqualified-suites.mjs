// Driver packages restored from upstream whose driver Noli has not qualified. Their code is
// unreachable, and their upstream suites assert behaviour Noli changed on purpose (failure reasons,
// update checks, the feedback tool), so a promotion typechecks and lints them but skips their tests.
// A package joins the suites when its driver joins QUALIFIED_DRIVERS (port plan, section 5.6).
//   node unqualified-suites.mjs             one skipped package directory per line
//   node unqualified-suites.mjs --run test  `vp run --cache test` in every other workspace package
import { execFileSync, spawnSync } from "node:child_process";
import * as path from "node:path";

import { QUALIFIED_DRIVERS } from "../../packages/contracts/src/qualifiedDrivers.ts";

const DRIVER_PACKAGES = {
  acpRegistry: "packages/provider-acp-registry",
  cursor: "packages/provider-cursor",
  fx: "packages/provider-fx",
  kiro: "packages/provider-kiro",
  muse: "packages/provider-muse",
  opencode: "packages/provider-opencode",
  pi: "packages/provider-pi",
};

const root = path.resolve(import.meta.dirname, "../..");
const skipped = Object.entries(DRIVER_PACKAGES)
  .filter(([driver]) => !QUALIFIED_DRIVERS.includes(driver))
  .map(([, dir]) => dir);

const task = process.argv[process.argv.indexOf("--run") + 1];
if (!process.argv.includes("--run")) {
  console.log(skipped.join("\n"));
} else {
  // The root package's own `test` is `vp run -r test`, which would bring the skipped suites back.
  const filters = JSON.parse(
    execFileSync("pnpm", ["-r", "ls", "--json", "--depth=-1"], { cwd: root, encoding: "utf8" }),
  )
    .filter((entry) => entry.path !== root && !skipped.includes(path.relative(root, entry.path)))
    .flatMap((entry) => ["--filter", entry.name]);
  const vp = path.join(root, "node_modules/.bin/vp");
  const result = spawnSync(vp, ["run", ...filters, "--cache", task], {
    cwd: root,
    stdio: "inherit",
  });
  process.exit(result.status ?? 1);
}
