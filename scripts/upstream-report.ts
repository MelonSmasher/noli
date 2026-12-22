// oxlint-disable effecttsgo/node-builtin-import, effecttsgo/global-console -- A maintainer script that reads git history.
// Writes the release report of .noli-prototype/UPSTREAM.md section 10 for an upstream range:
// `node scripts/upstream-report.ts <from> <to> [--out <file>] [--merge-conflicts <file>]`.
// Reads upstream's commit titles and paths, so it uses upstream's names.
import * as NodeChildProcess from "node:child_process";
import * as NodeFS from "node:fs";
import * as NodePath from "node:path";

import { rebrandPath, rebrandText } from "./rebrand.ts";
import { REMOVED_PATHS } from "./lib/rebrand-table.ts";
import {
  addedKeys,
  type ConflictClassification,
  type DependencyChange,
  dependencyChanges,
  HARNESSES,
  harnessOf,
  isNewMigration,
  parseConventionalTitle,
  parseLog,
  type ParsedCommit,
  protocolChange,
  SECURITY_BOUNDARIES,
  securityBoundaryOf,
  urlHosts,
} from "./lib/upstream.ts";

const TOOLS_ROOT = NodePath.resolve(import.meta.dirname, "..");
const SEAMS_FILE = ".noli-prototype/upstream/seams.json";
const ENVIRONMENT_CONTRACT = "packages/contracts/src/environment.ts";
const SETTINGS_CONTRACT = "packages/contracts/src/settings.ts";
const CONTRACTS_DIR = "packages/contracts/";

const git = (root: string, args: ReadonlyArray<string>) =>
  NodeChildProcess.execFileSync("git", ["-C", root, "-c", "core.quotePath=false", ...args], {
    encoding: "utf8",
    maxBuffer: 1 << 30,
  });

const showFile = (root: string, ref: string, path: string): string | undefined => {
  try {
    return git(root, ["show", `${ref}:${path}`]);
  } catch {
    return undefined;
  }
};

/** Every distinct match of an extended regex in a tree, case-insensitive, without binaries. */
const grepTree = (root: string, ref: string, pattern: string): Set<string> => {
  const result = NodeChildProcess.spawnSync(
    "git",
    [
      "-C",
      root,
      "grep",
      "-h",
      "-o",
      "-I",
      "-i",
      "-E",
      pattern,
      ref,
      "--",
      ":(exclude)pnpm-lock.yaml",
    ],
    { encoding: "utf8", maxBuffer: 1 << 30 },
  );
  return new Set(result.stdout.split("\n").filter(Boolean));
};

const shortSha = (sha: string) => sha.slice(0, 9);
const commitLine = (commit: ParsedCommit) => `- \`${shortSha(commit.sha)}\` ${commit.title}`;
const cell = (text: string | number | undefined) =>
  text === undefined ? "" : String(text).replaceAll("|", "\\|");

export interface ReportFacts {
  readonly commits: number;
  readonly paths: number;
  readonly features: number;
  readonly security: number;
  readonly migrations: number;
  readonly protocol: string;
  readonly dependencyChanges: number;
  readonly harness: number;
  readonly seams: number;
  readonly conflicts: number | undefined;
}

export interface Report {
  readonly markdown: string;
  readonly facts: ReportFacts;
}

export const renderConflicts = (conflicts: ReadonlyArray<ConflictClassification>): string => {
  const count = (predicate: (conflict: ConflictClassification) => boolean) =>
    conflicts.filter(predicate).length;
  const lines = [
    `${conflicts.length} conflicted paths: ${count((c) => c.kind === "content")} content, ${count((c) => c.kind === "test")} tests, ${count((c) => c.kind === "lockfile")} lockfile, ${count((c) => c.kind === "deleted-by-upstream")} deleted by upstream, ${count((c) => c.kind === "deleted-by-fork")} deleted by the fork.`,
    `The fork's side: ${count((c) => c.forkShape === "cut")} cuts, ${count((c) => c.forkShape === "trim")} trims, ${count((c) => c.forkShape === "addition")} additions. Resolved by rule: ${count((c) => c.resolution === "take-upstream")}; left for a person: ${count((c) => c.resolution === "manual")}.`,
  ];
  if (conflicts.some((conflict) => conflict.kind === "lockfile")) {
    lines.push(
      "",
      "`pnpm-lock.yaml` took upstream's copy: run `pnpm install` to add Noli's dependencies again.",
    );
  }
  lines.push(
    "",
    "| Path | Kind | Fork's side | Resolution |",
    "| ---- | ---- | ----------- | ---------- |",
    ...conflicts.map(
      (conflict) =>
        `| \`${cell(conflict.path)}\` | ${conflict.kind}${conflict.upstreamDeleted && conflict.kind === "test" ? " (deleted by upstream)" : ""} | ${conflict.forkShape} | ${conflict.resolution === "take-upstream" ? "took upstream's" : "open"} |`,
    ),
  );
  return lines.join("\n");
};

export const buildReport = (options: {
  readonly root: string;
  readonly from: string;
  readonly to: string;
  readonly conflicts?: ReadonlyArray<ConflictClassification> | undefined;
}): Report => {
  const { root, from, to } = options;
  const commits = parseLog(
    git(root, [
      "log",
      "--no-merges",
      "--format=%x1e%H%x1f%s",
      "--name-status",
      "--no-renames",
      `${from}..${to}`,
    ]),
  );
  const changed = git(root, ["diff", "--name-status", "--no-renames", from, to])
    .split("\n")
    .filter(Boolean)
    .map((line) => {
      const [status = "", path = ""] = line.split("\t");
      return { status, path };
    })
    // Vendored references are read, never built: their manifests are not upstream's dependencies.
    .filter(({ path }) => !path.startsWith(".repos/"));
  const touching = (predicate: (path: string) => boolean) =>
    commits.filter((commit) => commit.files.some((file) => predicate(file.path)));

  const titles = commits.map((commit) => ({ commit, title: parseConventionalTitle(commit.title) }));
  const byKind = new Map<string, number>();
  const byScope = new Map<string, number>();
  for (const { title } of titles) {
    byKind.set(title.type, (byKind.get(title.type) ?? 0) + 1);
    for (const scope of title.scopes.length > 0 ? title.scopes : ["(none)"]) {
      byScope.set(scope, (byScope.get(scope) ?? 0) + 1);
    }
  }
  const tally = (counts: Map<string, number>, label: string) => [
    `| ${label} | Commits |`,
    "| ---- | ------- |",
    ...[...counts]
      .toSorted((left, right) => right[1] - left[1] || left[0].localeCompare(right[0]))
      .map(([name, count]) => `| ${cell(name)} | ${count} |`),
  ];
  const features = titles.filter(({ title }) => title.type === "feat");

  const security = SECURITY_BOUNDARIES.map((boundary) => ({
    name: boundary.name,
    commits: touching((path) => securityBoundaryOf(path) === boundary.name),
  }));
  const securityCommits = touching((path) => securityBoundaryOf(path) !== undefined);

  const migrations = changed.filter((file) => isNewMigration(file.status, file.path));
  const protocol = protocolChange(
    showFile(root, from, ENVIRONMENT_CONTRACT),
    showFile(root, to, ENVIRONMENT_CONTRACT),
  );
  const protocolText = protocol.changed
    ? `changed: ${protocol.before ?? "none"} to ${protocol.after ?? "none"}`
    : `unchanged (${protocol.after ?? "not found"})`;
  const contractCommits = touching((path) => path.startsWith(CONTRACTS_DIR));
  const newSettings = addedKeys(
    showFile(root, from, SETTINGS_CONTRACT),
    showFile(root, to, SETTINGS_CONTRACT),
  );

  const dependencies: Array<DependencyChange> = changed
    .filter(
      (file) =>
        file.path === "package.json" ||
        file.path.endsWith("/package.json") ||
        file.path === "pnpm-workspace.yaml",
    )
    .flatMap((file) =>
      dependencyChanges(file.path, showFile(root, from, file.path), showFile(root, to, file.path)),
    );

  const harness = HARNESSES.map((name) => ({
    name,
    commits: touching((path) => harnessOf(path) === name),
  }));
  const harnessCommits = touching((path) => harnessOf(path) !== undefined);

  // seams.json holds the fork's (renamed) paths; upstream's paths are renamed to match them.
  const seamsPath = NodePath.join(TOOLS_ROOT, SEAMS_FILE);
  const seams = NodeFS.existsSync(seamsPath)
    ? (JSON.parse(NodeFS.readFileSync(seamsPath, "utf8")) as Array<{
        file: string;
        symbol: string;
      }>)
    : [];
  const seamFiles = new Set(seams.map((seam) => seam.file));
  const seamCommits = touching((path) => seamFiles.has(rebrandPath(path)));
  const seamDeleted = changed.filter(
    (file) => file.status.startsWith("D") && seamFiles.has(rebrandPath(file.path)),
  );

  // Added lines of the files that reach Noli: the rename deletes the removed paths.
  const diff = git(root, [
    "diff",
    "--unified=0",
    "--no-renames",
    from,
    to,
    "--",
    ".",
    ":(exclude)pnpm-lock.yaml",
  ]);
  const addedLines: Array<string> = [];
  let reachesNoli = true;
  for (const line of diff.split("\n")) {
    const header = /^\+\+\+ b\/(.*)$/.exec(line);
    if (header !== null) {
      const path = header[1] ?? "";
      reachesNoli = !REMOVED_PATHS.some((removed) =>
        removed.endsWith("/") ? path.startsWith(removed) : path === removed,
      );
    } else if (reachesNoli && line.startsWith("+") && !line.startsWith("+++")) {
      addedLines.push(line);
    }
  }
  const knownHosts = new Set(
    [...grepTree(root, from, "https?://[A-Za-z0-9.-]+")].flatMap((url) => urlHosts(url)),
  );
  const newHosts = [...new Set(addedLines.flatMap((line) => urlHosts(line)))]
    .filter((host) => !knownHosts.has(host))
    .toSorted();
  // A name the rename rewrites that the previous release did not have: the rename may need a rule.
  const NAME = "[A-Za-z0-9_.@-]*[tT]3[A-Za-z0-9_.@-]*";
  const knownNames = grepTree(root, from, NAME);
  const newNames = [
    ...new Set(addedLines.flatMap((line) => line.match(new RegExp(NAME, "g")) ?? [])),
  ]
    .filter((name) => !knownNames.has(name) && rebrandText(name, "x.ts") !== name)
    .toSorted();

  const section = (title: string, body: ReadonlyArray<string>) => [`## ${title}`, "", ...body, ""];
  const listOrNone = (lines: ReadonlyArray<string>) => (lines.length > 0 ? lines : ["None."]);

  const facts: ReportFacts = {
    commits: commits.length,
    paths: changed.length,
    features: features.length,
    security: securityCommits.length,
    migrations: migrations.length,
    protocol: protocolText,
    dependencyChanges: dependencies.length,
    harness: harnessCommits.length,
    seams: seamCommits.length,
    conflicts: options.conflicts?.length,
  };

  const markdown = [
    `# Upstream ${to.replace(/^refs\/upstream\/tags\//, "")}`,
    "",
    `Generated by \`scripts/upstream-report.ts ${from} ${to}\`. Upstream's names, before the rename.`,
    "",
    "| Commits | Paths changed | Features | Security list | Migrations | Protocol | Dependency changes | Harness commits | Around Noli's calls | Conflicted paths |",
    "| ------- | ------------- | -------- | ------------- | ---------- | -------- | ------------------ | --------------- | ------------------- | ---------------- |",
    `| ${facts.commits} | ${facts.paths} | ${facts.features} | ${facts.security} | ${facts.migrations} | ${protocolText} | ${facts.dependencyChanges} | ${facts.harness} | ${facts.seams} | ${facts.conflicts ?? "not merged"} |`,
    "",
    ...section("Commits by kind", tally(byKind, "Kind")),
    ...section("Commits by scope", tally(byScope, "Scope")),
    ...section(
      "Features",
      features.length === 0
        ? ["None."]
        : [
            "Decide each by UPSTREAM.md section 5 and record it in `decisions.md`.",
            "",
            "| Commit | Scope | Feature | Decision |",
            "| ------ | ----- | ------- | -------- |",
            ...features.map(
              ({ commit, title }) =>
                `| \`${shortSha(commit.sha)}\` | ${cell(title.scopes.join(", "))} | ${cell(title.subject)} | |`,
            ),
          ],
    ),
    ...section("Security list", [
      "Every commit touching a boundary of UPSTREAM.md section 6. For each: is it a security fix, and does Noli's own path (Mesh ingress, a paired machine's session, the fleet route) have the same flaw?",
      "",
      ...security.flatMap((boundary) => [
        `### ${boundary.name} (${boundary.commits.length})`,
        "",
        ...listOrNone(boundary.commits.map(commitLine)),
        "",
      ]),
    ]),
    ...section("Database migrations", listOrNone(migrations.map((file) => `- \`${file.path}\``))),
    ...section("Protocol and contracts", [
      `Orchestration protocol version: **${protocolText}**.`,
      "",
      `${contractCommits.length} commits touch \`packages/contracts\`:`,
      "",
      ...listOrNone(contractCommits.map(commitLine)),
    ]),
    ...section(
      "New settings",
      newSettings.length === 0
        ? ["None."]
        : [
            `Keys added to \`${SETTINGS_CONTRACT}\`. Decide per machine or for the fleet (port plan, section 5.5).`,
            "",
            ...newSettings.map((key) => `- \`${key}\``),
          ],
    ),
    ...section(
      "Dependencies",
      dependencies.length === 0
        ? ["None."]
        : [
            "| File | Section | Name | Before | After |",
            "| ---- | ------- | ---- | ------ | ----- |",
            ...dependencies.map(
              (change) =>
                `| \`${change.file}\` | ${change.section} | \`${cell(change.name)}\` | ${cell(change.before ?? "added")} | ${cell(change.after ?? "removed")} |`,
            ),
          ],
    ),
    ...section(
      "Harnesses",
      harness.flatMap((entry) => [
        `### ${entry.name} (${entry.commits.length})`,
        "",
        ...listOrNone(entry.commits.map(commitLine)),
        "",
      ]),
    ),
    ...section("Around Noli's calls", [
      `Commits touching a file listed in \`${SEAMS_FILE}\`. After the merge, check each call is still in place.`,
      "",
      ...listOrNone(seamCommits.map(commitLine)),
      ...(seamDeleted.length > 0
        ? [
            "",
            "Deleted by upstream, so Noli's call must move:",
            "",
            ...seamDeleted.map((file) => `- \`${file.path}\``),
          ]
        : []),
    ]),
    ...section("New destinations and names", [
      "Hosts in added lines that the previous release never named:",
      "",
      ...listOrNone(newHosts.map((host) => `- \`${host}\``)),
      "",
      "New names the rename rewrites; check that each comes out right:",
      "",
      ...listOrNone(newNames.map((name) => `- \`${name}\``)),
    ]),
    ...section(
      "Conflicts",
      options.conflicts === undefined ? ["Not merged yet."] : [renderConflicts(options.conflicts)],
    ),
  ].join("\n");

  return { markdown, facts };
};

if (import.meta.main) {
  const args = process.argv.slice(2);
  const flag = (name: string) => {
    const at = args.indexOf(name);
    if (at === -1) return undefined;
    const value = args[at + 1];
    if (value === undefined) throw new Error(`${name} needs a value`);
    args.splice(at, 2);
    return value;
  };
  const out = flag("--out");
  const conflictsFile = flag("--merge-conflicts");
  const [from, to] = args;
  if (from === undefined || to === undefined || args.length !== 2) {
    console.error(
      "usage: node scripts/upstream-report.ts <from> <to> [--out <file>] [--merge-conflicts <file>]",
    );
    process.exit(2);
  }
  const conflicts =
    conflictsFile === undefined
      ? undefined
      : (JSON.parse(NodeFS.readFileSync(conflictsFile, "utf8")) as Array<ConflictClassification>);
  const report = buildReport({ root: TOOLS_ROOT, from, to, conflicts });
  if (out === undefined) {
    process.stdout.write(report.markdown);
  } else {
    NodeFS.mkdirSync(NodePath.dirname(NodePath.resolve(out)), { recursive: true });
    NodeFS.writeFileSync(out, report.markdown);
    console.log(`wrote ${out}`);
  }
}
