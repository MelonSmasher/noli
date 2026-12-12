// @effect-diagnostics nodeBuiltinImport:off globalConsole:off - A build-time check over the source tree and the built app.
// Fails when T3 Code's identity appears in the product outside the required credit (port plan,
// section 5.7). A source file names T3 when scripts/rebrand.ts would still change it; `--built`
// also scans the built server, web and desktop bundles.
import * as NodeChildProcess from "node:child_process";
import * as NodeFS from "node:fs";
import * as NodePath from "node:path";

import { BINARY_EXTENSIONS, isOpaqueToken, KEPT_PATHS } from "./lib/rebrand-table.ts";
import { rebrandPath, rebrandText } from "./rebrand.ts";

const ROOT = NodePath.resolve(import.meta.dirname, "..");

/** The one sentence of credit the README carries, besides LICENSE and NOTICE. */
const README_CREDIT = /based on the MIT-licensed source of T3 Code/;

/** Names that identify T3 in a minified bundle, where bare `t3` may be a mangled variable. */
const BUILT_IDENTITY =
  /T3 Code|T3CODE|t3code|@t3tools\/|t3\.codes|pingdotgg|well-known\/t3\b|T3 Tools|com\.t3tools/g;
const BUILT_ROOTS = ["apps/server/dist", "apps/desktop/dist-electron"];
const BUILT_EXTENSIONS = /\.(?:mjs|cjs|js|html|json|webmanifest|css|svg|xml|desktop)$/;

const findings: Array<string> = [];

const files = NodeChildProcess.execFileSync("git", ["-C", ROOT, "ls-files", "-z"], {
  encoding: "utf8",
  maxBuffer: 1 << 28,
})
  .split("\0")
  .filter(Boolean);
for (const file of files) {
  if (KEPT_PATHS.some((pattern) => pattern.test(file))) continue;
  if (rebrandPath(file) !== file) findings.push(`${file}: the path names T3`);
  const absolute = NodePath.join(ROOT, file);
  if (BINARY_EXTENSIONS[NodePath.extname(file).toLowerCase()] === true) continue;
  if (NodeFS.lstatSync(absolute, { throwIfNoEntry: false })?.isFile() !== true) continue;
  const bytes = NodeFS.readFileSync(absolute, { flag: "r" });
  if (bytes.subarray(0, 8000).includes(0)) continue;
  const text = bytes.toString("utf8");
  // The rules never add or remove a line break, so the renamed lines pair up with the originals.
  const lines = text.split("\n");
  const renamed = rebrandText(text, file).split("\n");
  const index = lines.findIndex(
    (line, at) => line !== renamed[at] && !(file === "README.md" && README_CREDIT.test(line)),
  );
  if (index !== -1) findings.push(`${file}:${index + 1}: ${lines[index]?.trim().slice(0, 160)}`);
}

if (process.argv.includes("--built")) {
  const walk = (dir: string): Array<string> =>
    NodeFS.readdirSync(dir, { withFileTypes: true }).flatMap((entry) =>
      entry.isDirectory() ? walk(NodePath.join(dir, entry.name)) : [NodePath.join(dir, entry.name)],
    );
  for (const root of BUILT_ROOTS) {
    const dir = NodePath.join(ROOT, root);
    if (!NodeFS.existsSync(dir)) {
      findings.push(`${root}: not built; run the build first`);
      continue;
    }
    for (const file of walk(dir).filter((path) => BUILT_EXTENSIONS.test(path))) {
      const text = NodeFS.readFileSync(file, "utf8");
      // A match inside inlined base64 (wasm, fonts, images) is data, not a name.
      const match = [...text.matchAll(BUILT_IDENTITY)].find((found) => {
        const before = /[A-Za-z0-9+/=_-]*$/.exec(text.slice(0, found.index))?.[0] ?? "";
        const after =
          /^[A-Za-z0-9+/=_-]*/.exec(text.slice(found.index + found[0].length))?.[0] ?? "";
        return !isOpaqueToken(before + found[0] + after);
      });
      if (match === undefined) continue;
      const around = text
        .slice(Math.max(0, match.index - 60), match.index + 60)
        .replaceAll("\n", " ");
      findings.push(`${NodePath.relative(ROOT, file)}: …${around}…`);
    }
  }
}

if (findings.length > 0) {
  console.log(findings.join("\n"));
  console.log(`identity check failed: ${findings.length} place(s) still name T3`);
  process.exit(1);
}
console.log("identity check passed");
