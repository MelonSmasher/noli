// oxlint-disable effecttsgo/node-builtin-import, effecttsgo/global-console -- A build-time check over the source tree and the built app.
// Fails when T3 Code's identity appears in the product outside the required credit (port plan,
// section 5.7). A source file names T3 when scripts/rebrand.ts would still change it; `--built`
// also scans the table's built artifacts.
//   node scripts/check-identity.ts [--built] [--table <module>] [--root <git work tree>]
// The root defaults to the working directory and the table to scripts/lib/rebrand-table.ts.
import * as NodeChildProcess from "node:child_process";
import * as NodeFS from "node:fs";
import * as NodePath from "node:path";
import * as NodeUtil from "node:util";

import { licenceAttributionSpans, licenceRecords, withinSpans } from "./lib/licence-attribution.ts";
import { isOpaqueToken } from "./lib/rebrand-table.ts";
import { loadRebrandTable, makeRebrand, readTrackedText } from "./rebrand.ts";

const { values } = NodeUtil.parseArgs({
  options: {
    built: { type: "boolean" },
    table: { type: "string" },
    root: { type: "string" },
  },
});
const ROOT = NodePath.resolve(values.root ?? ".");
const { table, rebrandText, renamedPath, isKept } = makeRebrand(
  await loadRebrandTable(values.table),
);

/** The one sentence of credit the README carries, besides LICENSE and NOTICE. */
const README_CREDIT = /based on the MIT-licensed source of T3 Code/;

/** Names that identify T3 in a minified bundle, where bare `t3` may be a mangled variable. */
const BUILT_IDENTITY =
  /T3 Code|T3CODE|t3code|@t3tools\/|t3\.codes|pingdotgg|well-known\/t3\b|T3 Tools|com\.t3tools/g;

const findings: Array<string> = [];

const files = NodeChildProcess.execFileSync("git", ["-C", ROOT, "ls-files", "-z"], {
  encoding: "utf8",
  maxBuffer: 1 << 28,
})
  .split("\0")
  .filter(Boolean);
for (const file of files) {
  if (renamedPath(file) !== file) findings.push(`${file}: the path names T3`);
  if (isKept(file)) continue;
  const absolute = NodePath.join(ROOT, file);
  if (NodeFS.lstatSync(absolute, { throwIfNoEntry: false })?.isFile() !== true) continue;
  const text = readTrackedText(absolute, file);
  if (text === undefined) continue;
  // The rules never add or remove a line break, so the renamed lines pair up with the originals.
  const lines = text.split("\n");
  const renamed = rebrandText(text, file).split("\n");
  const index = lines.findIndex(
    (line, at) => line !== renamed[at] && !(file === "README.md" && README_CREDIT.test(line)),
  );
  if (index !== -1) findings.push(`${file}:${index + 1}: ${lines[index]?.trim().slice(0, 160)}`);
}

if (values.built === true) {
  const walk = (dir: string): Array<string> =>
    NodeFS.readdirSync(dir, { withFileTypes: true }).flatMap((entry) =>
      entry.isDirectory() ? walk(NodePath.join(dir, entry.name)) : [NodePath.join(dir, entry.name)],
    );
  // Licence attribution: exact records of the generated licence manifests.
  const licences = new Set<string>();
  for (const manifest of table.BUILT_LICENCE_RECORDS ?? []) {
    const file = NodePath.join(ROOT, manifest);
    if (!NodeFS.existsSync(file)) {
      findings.push(`${manifest}: not built; run the build first`);
      continue;
    }
    try {
      for (const record of licenceRecords(NodeFS.readFileSync(file, "utf8"))) licences.add(record);
    } catch (error) {
      const reason = error instanceof Error ? error.message : String(error);
      findings.push(`${manifest}: not a licence manifest (${reason})`);
    }
  }
  for (const root of table.BUILT_ROOTS) {
    const dir = NodePath.join(ROOT, root);
    if (!NodeFS.existsSync(dir)) {
      findings.push(`${root}: not built; run the build first`);
      continue;
    }
    for (const file of walk(dir).filter((path) => table.BUILT_EXTENSIONS.test(path))) {
      const text = NodeFS.readFileSync(file, "utf8");
      const attribution = licences.size > 0 ? licenceAttributionSpans(text, licences) : [];
      // A match inside inlined base64 (wasm, fonts, images) is data, not a name.
      const match = [...text.matchAll(BUILT_IDENTITY)].find((found) => {
        if (withinSpans(found.index, found[0].length, attribution)) return false;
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
