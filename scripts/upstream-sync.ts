// oxlint-disable effecttsgo/node-builtin-import, effecttsgo/global-console, effecttsgo/global-date, effecttsgo/global-fetch -- A maintainer script that drives git, pnpm and the promotion.
// Takes an upstream stable release (.noli-prototype/UPSTREAM.md section 3, steps 2 to 6):
// `node scripts/upstream-sync.ts <vX.Y.Z> [--no-promote] [--promote-anyway]`, or rehearses a
// nightly on throwaway refs: `node scripts/upstream-sync.ts --rehearse [<nightly tag>|latest]`.
import * as NodeChildProcess from "node:child_process";
import * as NodeFS from "node:fs";
import * as NodeOS from "node:os";
import * as NodePath from "node:path";

import {
  type ConflictClassification,
  classifyConflict,
  isStableTag,
  LOCKFILE,
  newestNightly,
} from "./lib/upstream.ts";
import { buildReport, type Report } from "./upstream-report.ts";

const TOOLS_ROOT = NodePath.resolve(import.meta.dirname, "..");
const git = (args: ReadonlyArray<string>, cwd = TOOLS_ROOT, input?: string) =>
  NodeChildProcess.execFileSync("git", args, {
    cwd,
    encoding: "utf8",
    maxBuffer: 1 << 30,
    ...(input === undefined ? {} : { input }),
  }).trim();
const gitSucceeds = (args: ReadonlyArray<string>, cwd = TOOLS_ROOT) =>
  NodeChildProcess.spawnSync("git", args, { cwd, stdio: "ignore" }).status === 0;

// The main checkout, even when this script runs from a linked worktree; its siblings hold the
// reused worktrees, as `.noli-prototype/promote.mjs` does with `<main>-promote`.
const MAIN = NodePath.dirname(NodePath.resolve(TOOLS_ROOT, git(["rev-parse", "--git-common-dir"])));
const UPSTREAM_TREE = `${MAIN}-upstream`;
const SYNC_TREE = `${MAIN}-sync`;
const RECORDS = NodePath.join(TOOLS_ROOT, ".noli-prototype/upstream");
// The prototype's machine-local cache root.
const CACHE = NodePath.join(NodeOS.homedir(), ".cache/noli-t3-prototype/upstream");
const LOCAL_REHEARSALS = NodePath.join(CACHE, "rehearsals.md");

// `origin` is this repository. Upstream is fetched by URL, never as a remote: `gh` and Noli's forge
// would take a remote named `upstream` as the default repository.
const FORK = "origin";
const UPSTREAM = "https://github.com/pingdotgg/t3code.git";
/** Upstream's tags live apart from Noli's, which share their version numbers. */
const upstreamTag = (tag: string) => `refs/upstream/tags/${tag}`;
const STABLE = "refs/heads/next/upstream-stable";
const RENAMED = "refs/heads/next/upstream-noli";
const STAGING = `refs/remotes/${FORK}/staging`;
const PROMOTED = `refs/remotes/${FORK}/main`;
/** `next/upstream-stable`'s first commit holds this tag's tree and predates the trailer. */
const BASE_TAG = "v0.1.15";
const TRAILER = "Upstream-Tag";

const say = (message: string) => console.log(`upstream-sync: ${message}`);
const today = () => new Date().toLocaleDateString("sv-SE");

const tagOf = (ref: string): string => {
  const tag = git(["log", "-1", `--format=%(trailers:key=${TRAILER},valueonly)`, ref]);
  if (tag !== "") return tag;
  if (git(["rev-list", "--parents", "-n", "1", ref]).split(" ").length === 1) return BASE_TAG;
  throw new Error(`${ref} has no ${TRAILER} trailer`);
};

const commitTree = (tree: string, parent: string, message: string) =>
  git(["commit-tree", tree, "-p", parent, "-F", "-"], TOOLS_ROOT, message);

/** Compare-and-swap: fails when someone moved the branch since it was read. */
const advance = (ref: string, next: string, previous: string, reason: string) =>
  git(["update-ref", "-m", `upstream-sync: ${reason}`, ref, next, previous]);

/** The tag and the commits since the previous stable tag, not upstream's whole history. */
const fetchTag = (tag: string, previous: string) => {
  const refspec = `+refs/tags/${tag}:${upstreamTag(tag)}`;
  if (git(["rev-parse", "--is-shallow-repository"]) !== "true") {
    git(["fetch", "--no-tags", UPSTREAM, refspec]);
    return;
  }
  const excluded = NodeChildProcess.spawnSync(
    "git",
    ["fetch", "--no-tags", `--shallow-exclude=${previous}`, UPSTREAM, refspec],
    { cwd: TOOLS_ROOT, stdio: "inherit" },
  );
  if (excluded.status === 0) return;
  say("the server refused --shallow-exclude; fetching the tag, then the range by date");
  git(["fetch", "--no-tags", "--depth=1", UPSTREAM, refspec]);
  const since = git(["log", "-1", "--format=%cI", `${upstreamTag(previous)}^{commit}`]);
  git(["fetch", "--no-tags", `--shallow-since=${since}`, UPSTREAM, refspec]);
};

/** staging and main as the fork has them now. */
const fetchFork = () =>
  git([
    "fetch",
    "--no-tags",
    FORK,
    `+refs/heads/staging:${STAGING}`,
    `+refs/heads/main:${PROMOTED}`,
  ]);

/**
 * A checkout made after the cut-over has neither upstream branch. The renamed one resumes at the
 * last rename merged into staging, so the next merge finds the right base; the stable one starts
 * again from that release's snapshot.
 */
const seedUpstreamBranches = () => {
  if (!gitSucceeds(["rev-parse", "-q", "--verify", RENAMED])) {
    const format = `--format=%H%x09%s%x09%(trailers:key=${TRAILER},valueonly)`;
    const merged = git(["log", "--date-order", "--no-merges", format, STAGING])
      .split("\n")
      .map((line) => line.split("\t"))
      .find(([, subject = "", tag = ""]) => /^Upstream \S+, renamed/.test(subject) && tag !== "");
    if (merged === undefined) throw new Error("staging holds no renamed upstream release");
    advance(RENAMED, merged[0] ?? "", "", "seed from staging");
    say(
      `next/upstream-noli: seeded at ${merged[0]?.slice(0, 9)}, the ${merged[2]} rename staging holds`,
    );
  }
  if (!gitSucceeds(["rev-parse", "-q", "--verify", STABLE])) {
    const tag = tagOf(RENAMED);
    fetchTag(tag, tag);
    const tree = git(["rev-parse", `${upstreamTag(tag)}^{tree}`]);
    const snapshot = git(["commit-tree", tree, "-F", "-"], TOOLS_ROOT, snapshotMessage(tag));
    advance(STABLE, snapshot, "", `seed ${tag}`);
    say(`next/upstream-stable: seeded at ${snapshot.slice(0, 9)}, holding ${tag}`);
  }
};

const snapshotMessage = (tag: string) =>
  `Upstream ${tag} source snapshot\n\nThe tree of upstream tag ${tag} (${git(["rev-parse", `${upstreamTag(tag)}^{commit}`])}), without its history.\n\n${TRAILER}: ${tag}\n`;
const renamedMessage = (tag: string) =>
  `Upstream ${tag}, renamed\n\nThe tree of upstream tag ${tag} after scripts/rebrand.ts (port plan, sections 5.7 and 14).\n\n${TRAILER}: ${tag}\n`;

/** Checks out `ref` in a reused sibling worktree, created on first use. */
const resetWorktree = (path: string, ref: string, clean: ReadonlyArray<string>) => {
  if (!NodeFS.existsSync(path)) {
    git(["worktree", "add", "--detach", path, ref]);
    return;
  }
  // A hard reset also ends a merge in progress, even after an install rewrote the lockfile.
  git(["reset", "-q", "--hard"], path);
  git(["clean", "-q", ...clean], path);
  git(["checkout", "-q", "-f", "--detach", ref], path);
};

/** Step 3: the tag's tree renamed, as a tree id. */
const renameTag = (tag: string): string => {
  resetWorktree(UPSTREAM_TREE, upstreamTag(tag), ["-fdx"]);
  say(`renaming ${tag} in ${UPSTREAM_TREE}`);
  NodeChildProcess.execFileSync(
    process.execPath,
    [NodePath.join(TOOLS_ROOT, "scripts/rebrand.ts"), UPSTREAM_TREE],
    { cwd: TOOLS_ROOT, stdio: "inherit" },
  );
  git(["add", "-A"], UPSTREAM_TREE);
  return git(["write-tree"], UPSTREAM_TREE);
};

/** The next/sync-* branch the sync worktree holds: a sync someone is resolving. */
const openSync = (): string | undefined => {
  if (!NodeFS.existsSync(SYNC_TREE)) return undefined;
  const current = NodeChildProcess.spawnSync("git", ["symbolic-ref", "-q", "HEAD"], {
    cwd: SYNC_TREE,
    encoding: "utf8",
  }).stdout.trim();
  return current.startsWith("refs/heads/next/sync-") ? current : undefined;
};

const refuseOpenSync = () => {
  const open = openSync();
  if (open !== undefined) {
    throw new Error(
      `${SYNC_TREE} holds ${open}, a sync in progress; land it, then \`git checkout --detach\` there and delete the branch`,
    );
  }
};

/** True when stable tag `a` names an older release than `b`. */
const olderThan = (a: string, b: string) => {
  const parts = (tag: string) => tag.slice(1).split(".").map(Number);
  const [x, y] = [parts(a), parts(b)];
  const at = x.findIndex((part, index) => part !== y[index]);
  return at !== -1 && (x[at] ?? 0) < (y[at] ?? 0);
};

/** Step 6: merges `ref` into a new branch cut from staging in the sync worktree. */
const mergeIntoBranch = (branch: string, ref: string, tag: string, rerere: boolean) => {
  refuseOpenSync();
  if (gitSucceeds(["rev-parse", "-q", "--verify", `refs/heads/${branch}`])) {
    throw new Error(`branch ${branch} already exists; finish it or delete it first`);
  }
  // Ignored files stay: node_modules and build caches are reused between runs.
  resetWorktree(SYNC_TREE, STAGING, ["-fd"]);
  git(["checkout", "-q", "--no-track", "-b", branch, STAGING], SYNC_TREE);
  say(`merging ${ref} into ${branch} in ${SYNC_TREE}`);
  const merge = NodeChildProcess.spawnSync(
    "git",
    [
      "-c",
      `rerere.enabled=${rerere}`,
      "merge",
      "--no-ff",
      "--no-commit",
      "-m",
      `Merge upstream ${tag}`,
      ref,
    ],
    { cwd: SYNC_TREE, encoding: "utf8", maxBuffer: 1 << 30 },
  );
  if (
    merge.status !== 0 &&
    !gitSucceeds(["rev-parse", "-q", "--verify", "MERGE_HEAD"], SYNC_TREE)
  ) {
    throw new Error(`merge failed:\n${merge.stdout}${merge.stderr}`);
  }
};

const chunks = <T>(items: ReadonlyArray<T>, size = 200): Array<ReadonlyArray<T>> =>
  Array.from({ length: Math.ceil(items.length / size) }, (_, index) =>
    items.slice(index * size, (index + 1) * size),
  );

/** Every conflicted path of the merge in progress, classified by section 3 step 7. */
const classifyConflicts = (): Array<ConflictClassification> => {
  const stages = new Map<string, Set<string>>();
  for (const entry of git(["ls-files", "-u", "-z"], SYNC_TREE).split("\0").filter(Boolean)) {
    const [meta = "", path = ""] = entry.split("\t");
    const stage = meta.split(" ")[2] ?? "";
    stages.set(path, (stages.get(path) ?? new Set()).add(stage));
  }
  const base = git(["merge-base", "HEAD", "MERGE_HEAD"], SYNC_TREE);
  const forkLines = new Map<string, { added: number | undefined; removed: number | undefined }>();
  for (const entry of git(["diff", "--numstat", "--no-renames", "-z", base, "HEAD"], SYNC_TREE)
    .split("\0")
    .filter(Boolean)) {
    const [added = "-", removed = "-", path = ""] = entry.split("\t");
    forkLines.set(path, {
      added: added === "-" ? undefined : Number(added),
      removed: removed === "-" ? undefined : Number(removed),
    });
  }
  const unchanged = { added: 0, removed: 0 };
  return [...stages]
    .toSorted(([left], [right]) => left.localeCompare(right))
    .map(([path, present]) => {
      const lines = forkLines.get(path) ?? unchanged;
      return classifyConflict({
        path,
        fork: present.has("2"),
        upstream: present.has("3"),
        forkAdded: lines.added,
        forkRemoved: lines.removed,
      });
    });
};

/** Resolves paths to one side's version, or to a deletion where that side deleted the file. */
const resolveTo = (side: "ours" | "theirs", conflicts: ReadonlyArray<ConflictClassification>) => {
  const deleted = (conflict: ConflictClassification) =>
    side === "theirs" ? conflict.upstreamDeleted : conflict.forkDeleted;
  for (const batch of chunks(conflicts.filter((conflict) => !deleted(conflict)))) {
    const paths = batch.map((conflict) => conflict.path);
    git(["checkout", `--${side}`, "--", ...paths], SYNC_TREE);
    git(["add", "--", ...paths], SYNC_TREE);
  }
  for (const batch of chunks(conflicts.filter(deleted))) {
    git(["rm", "-q", "--", ...batch.map((conflict) => conflict.path)], SYNC_TREE);
  }
};

const writeFile = (path: string, text: string) => {
  NodeFS.mkdirSync(NodePath.dirname(path), { recursive: true });
  NodeFS.writeFileSync(path, text);
};

const summarize = (conflicts: ReadonlyArray<ConflictClassification>) => {
  const byKind = new Map<string, number>();
  for (const conflict of conflicts) byKind.set(conflict.kind, (byKind.get(conflict.kind) ?? 0) + 1);
  say(
    `${conflicts.length} conflicted paths (${[...byKind].map(([kind, count]) => `${count} ${kind}`).join(", ") || "none"})`,
  );
};

const REHEARSAL_HEADER = [
  "| Date | Tag | Conflicted paths | Type errors | Identity |",
  "| ---- | --- | ---------------- | ----------- | -------- |",
];
const rowTag = (row: string) => row.split("|")[2]?.trim();
const tableRows = (path: string) =>
  NodeFS.existsSync(path)
    ? NodeFS.readFileSync(path, "utf8")
        .split("\n")
        .filter((line) => /^\| \d{4}-\d{2}-\d{2} \|/.test(line))
    : [];

const appendRows = (path: string, header: ReadonlyArray<string>, rows: ReadonlyArray<string>) => {
  const existing = NodeFS.existsSync(path) ? NodeFS.readFileSync(path, "utf8") : "";
  const base = existing === "" ? `${header.join("\n")}\n` : existing.replace(/\n*$/, "\n");
  writeFile(path, base + rows.map((row) => `${row}\n`).join(""));
};

const publishedDate = async (tag: string): Promise<string> => {
  const match = /github\.com[/:]([^/]+)\/([^/]+?)(?:\.git)?\/?$/.exec(UPSTREAM);
  if (match === null) return "";
  try {
    const response = await fetch(
      `https://api.github.com/repos/${match[1]}/${match[2]}/releases/tags/${tag}`,
      { headers: { accept: "application/vnd.github+json" } },
    );
    if (!response.ok) return "";
    const release = (await response.json()) as { published_at?: string };
    return release.published_at?.slice(0, 10) ?? "";
  } catch {
    return "";
  }
};

/** One `LEDGER.md` row per tag; a rerun replaces the tag's row. */
const recordLedger = (tag: string, row: string) => {
  const path = NodePath.join(RECORDS, "LEDGER.md");
  const lines = NodeFS.readFileSync(path, "utf8").replace(/\n*$/, "").split("\n");
  const at = lines.findIndex((line) => line.startsWith(`| ${tag} |`));
  if (at === -1) lines.push(row);
  else lines[at] = row;
  NodeFS.writeFileSync(path, `${lines.join("\n")}\n`);
};

/**
 * Rule 7: what is waiting on staging is promoted before the release lands beside it. Promoting
 * is the staging → main PR, whose required check runs the promotion; nothing else moves main.
 */
const requirePromoted = (anyway: boolean) => {
  const staging = git(["rev-parse", STAGING]).slice(0, 9);
  if (gitSucceeds(["merge-base", "--is-ancestor", STAGING, PROMOTED])) {
    say("nothing waiting on staging");
    return;
  }
  if (anyway) {
    say(`staging (${staging}) is not in main yet; going on because of --promote-anyway`);
    return;
  }
  throw new Error(
    `staging (${staging}) is not in main yet: land the staging → main PR, then rerun, or pass --promote-anyway to merge beside it`,
  );
};

const syncStable = async (tag: string, options: { promote: boolean; anyway: boolean }) => {
  if (!isStableTag(tag)) throw new Error(`${tag} is not a stable tag (vX.Y.Z)`);
  refuseOpenSync();
  fetchFork();
  // Step 5 first, so that a stop leaves both upstream branches where they were.
  if (options.promote) requirePromoted(options.anyway);
  else say("--no-promote: not checking that staging is promoted");
  seedUpstreamBranches();
  const renamedTag = tagOf(RENAMED);
  const renamedLanded = gitSucceeds(["merge-base", "--is-ancestor", RENAMED, STAGING]);
  if (renamedTag === tag && renamedLanded) throw new Error(`staging already holds ${tag}`);
  // The next merge's base is the last rename; a squashed or unlanded sync would lose it.
  if (renamedTag !== tag && !renamedLanded) {
    throw new Error(
      `next/upstream-noli (${renamedTag}) is not in staging: land that sync with a merge commit (squashed or abandoned: see .noli-prototype/upstream/README.md)`,
    );
  }
  const tip = tagOf(STABLE);
  if (olderThan(tag, tip)) throw new Error(`${tag} is older than ${tip}, the last release taken`);
  const previous = tip === tag ? tagOf(`${STABLE}^`) : tip;

  // Step 2: import.
  fetchTag(tag, previous);
  if (tip === tag) {
    say(`next/upstream-stable already holds ${tag}`);
  } else {
    const old = git(["rev-parse", STABLE]);
    const commit = commitTree(
      git(["rev-parse", `${upstreamTag(tag)}^{tree}`]),
      old,
      snapshotMessage(tag),
    );
    advance(STABLE, commit, old, `import ${tag}`);
    say(`next/upstream-stable: ${commit.slice(0, 9)} holds ${tag}`);
  }

  // Step 3: rename.
  if (tagOf(RENAMED) === tag) {
    say(`next/upstream-noli already holds ${tag}`);
  } else {
    const old = git(["rev-parse", RENAMED]);
    const commit = commitTree(renameTag(tag), old, renamedMessage(tag));
    advance(RENAMED, commit, old, `rename ${tag}`);
    say(`next/upstream-noli: ${commit.slice(0, 9)} holds ${tag}, renamed`);
  }

  // Step 4: report, rewritten with the conflicts after the merge.
  const reportPath = NodePath.join(RECORDS, "reports", `${tag}.md`);
  const range = { root: TOOLS_ROOT, from: upstreamTag(previous), to: upstreamTag(tag) };
  let report: Report = buildReport(range);
  writeFile(reportPath, report.markdown);
  say(`report: ${reportPath}`);

  // Step 6: merge, resolving only the two mechanical rules.
  const branch = `next/sync-${tag}`;
  mergeIntoBranch(branch, RENAMED, tag, true);
  const base = git(["merge-base", "HEAD", "MERGE_HEAD"], SYNC_TREE);
  const conflicts = classifyConflicts();
  resolveTo(
    "theirs",
    conflicts.filter((conflict) => conflict.resolution === "take-upstream"),
  );
  writeFile(NodePath.join(CACHE, "conflicts", `${tag}.json`), JSON.stringify(conflicts, null, 2));
  report = buildReport({ ...range, conflicts });
  writeFile(reportPath, report.markdown);

  const forkEdits = git(["diff", "--name-status", "--no-renames", base, STAGING])
    .split("\n")
    .filter((line) => line.startsWith("M\t") && line.slice(2) !== LOCKFILE).length;
  recordLedger(
    tag,
    `| ${tag} | ${await publishedDate(tag)} | | ${report.facts.commits} | ${conflicts.length} | ${forkEdits} | | | | ${report.facts.protocol} |`,
  );

  const repoRehearsals = NodePath.join(RECORDS, "rehearsals.md");
  const known = new Set(tableRows(repoRehearsals).map(rowTag));
  const folded = tableRows(LOCAL_REHEARSALS).filter((row) => !known.has(rowTag(row)));
  if (folded.length > 0) appendRows(repoRehearsals, REHEARSAL_HEADER, folded);

  summarize(conflicts);
  const open = conflicts.filter((conflict) => conflict.resolution === "manual");
  for (const conflict of open)
    say(`  open: ${conflict.path} (${conflict.kind}, fork ${conflict.forkShape})`);
  if (conflicts.some((conflict) => conflict.kind === "lockfile")) {
    say(
      `${LOCKFILE} took upstream's copy: run \`pnpm install\` in ${SYNC_TREE} to add Noli's dependencies again`,
    );
  }
  say(
    `next: resolve the ${open.length} open paths in ${SYNC_TREE} by UPSTREAM.md section 3 step 7, run the checks of step 8, commit the merge with ${NodePath.relative(TOOLS_ROOT, reportPath)}, LEDGER.md and rehearsals.md`,
  );
};

const rehearse = async (requested: string) => {
  let tag = requested;
  const rehearsed = new Set(tableRows(LOCAL_REHEARSALS).map(rowTag));
  if (requested === "latest") {
    const remote = git(["ls-remote", "--tags", UPSTREAM, "refs/tags/v*-nightly*"])
      .split("\n")
      .map((line) => line.split("\t")[1]?.replace(/^refs\/tags\//, "") ?? "")
      .filter((name) => name !== "" && !name.endsWith("^{}"));
    const newest = newestNightly(remote);
    if (newest === undefined || rehearsed.has(newest)) return;
    tag = newest;
  }
  if (isStableTag(tag)) throw new Error(`${tag} is a stable tag; rehearse nightlies only`);
  // A rehearsal resets the sync worktree; never under a sync being resolved there.
  const open = openSync();
  if (open !== undefined) {
    say(`skipping the rehearsal: ${SYNC_TREE} holds ${open}, a sync in progress`);
    return;
  }
  fetchFork();
  seedUpstreamBranches();
  const previous = tagOf(STABLE);
  say(`rehearsing ${tag} against ${previous}`);

  // Steps 2 and 3, on throwaway refs only.
  fetchTag(tag, previous);
  const stable = commitTree(
    git(["rev-parse", `${upstreamTag(tag)}^{tree}`]),
    git(["rev-parse", STABLE]),
    snapshotMessage(tag),
  );
  git(["update-ref", "refs/rehearsal/upstream-stable", stable]);
  const renamedRef = `refs/rehearsal/upstream-noli/${tag}`;
  const renamed = commitTree(renameTag(tag), git(["rev-parse", RENAMED]), renamedMessage(tag));
  git(["update-ref", renamedRef, renamed]);

  // Step 6, then a mechanical resolution that exists only to measure.
  const branch = `rehearsal/sync-${tag}`;
  const clearRehearsal = () => {
    if (NodeFS.existsSync(SYNC_TREE)) {
      git(["reset", "-q", "--hard"], SYNC_TREE);
      git(["checkout", "-q", "--detach"], SYNC_TREE);
    }
    if (gitSucceeds(["rev-parse", "-q", "--verify", `refs/heads/${branch}`])) {
      git(["branch", "-q", "-D", branch]);
    }
  };
  // A rehearsal branch is throwaway; one left by an interrupted run is cleared, not refused.
  clearRehearsal();
  try {
    mergeIntoBranch(branch, renamedRef, tag, false);
    const conflicts = classifyConflicts();
    summarize(conflicts);
    resolveTo(
      "theirs",
      conflicts.filter((conflict) => conflict.resolution === "take-upstream"),
    );
    resolveTo(
      "ours",
      conflicts.filter((conflict) => conflict.resolution === "manual"),
    );
    writeFile(NodePath.join(CACHE, "conflicts", `${tag}.json`), JSON.stringify(conflicts, null, 2));

    const logs = NodePath.join(CACHE, "rehearsals");
    const run = (command: string, args: ReadonlyArray<string>, cwd = SYNC_TREE) => {
      const result = NodeChildProcess.spawnSync(command, args, {
        cwd,
        encoding: "utf8",
        maxBuffer: 1 << 30,
      });
      return {
        ok: result.status === 0,
        stdout: result.stdout,
        output: `${result.stdout}${result.stderr}`,
      };
    };
    say("pnpm install");
    const installed =
      run("pnpm", ["install", "--offline", "--frozen-lockfile"]).ok ||
      run("pnpm", ["install", "--prefer-offline", "--no-frozen-lockfile"]).ok;
    let typeErrors = "install failed";
    if (installed) {
      // Every workspace package, each on its own: `vp run -r typecheck` stops at the first
      // failure, and upstream's packages may no longer carry a `typecheck` script. An error in a
      // shared file is reported by each package that imports it, so errors count by location.
      say("typechecking every workspace package");
      const packages = (
        JSON.parse(run("pnpm", ["-r", "ls", "--json", "--depth=-1"]).stdout) as Array<{
          path: string;
        }>
      )
        .map((entry) => entry.path)
        .filter(
          (dir) => dir !== SYNC_TREE && NodeFS.existsSync(NodePath.join(dir, "tsconfig.json")),
        );
      const compiler = NodePath.join(SYNC_TREE, "node_modules/.bin/effect-tsgo");
      const errors = new Set<string>();
      let output = "";
      for (const dir of packages) {
        const result = run(compiler, ["tsrs", "--noEmit"], dir);
        output += `## ${NodePath.relative(SYNC_TREE, dir)}\n${result.output}\n`;
        for (const match of result.output.matchAll(/^(.+?)\((\d+),(\d+)\): error (TS\d+)/gm)) {
          const file = NodePath.relative(SYNC_TREE, NodePath.resolve(dir, match[1] ?? ""));
          errors.add(`${file}(${match[2]},${match[3]}) ${match[4]}`);
        }
      }
      writeFile(NodePath.join(logs, `${tag}.typecheck.log`), output);
      typeErrors = String(errors.size);
    }
    const identity = run(process.execPath, ["scripts/check-identity.ts"]);
    writeFile(NodePath.join(logs, `${tag}.identity.log`), identity.output);
    const identityResult = identity.ok
      ? "passed"
      : `failed: ${/failed: (\d+)/.exec(identity.output)?.[1] ?? "?"} places`;

    const report = buildReport({
      root: TOOLS_ROOT,
      from: upstreamTag(previous),
      to: upstreamTag(tag),
      conflicts,
    });
    const reportPath = NodePath.join(logs, `${tag}.md`);
    writeFile(reportPath, report.markdown);
    const row = `| ${today()} | ${tag} | ${conflicts.length} | ${typeErrors} | ${identityResult} |`;
    appendRows(LOCAL_REHEARSALS, REHEARSAL_HEADER, [row]);
    say(`report: ${reportPath}`);
    say(row);
  } finally {
    clearRehearsal();
  }
};

if (import.meta.main) {
  // A machine that also runs promotions names a shared lock (NOLI_HEAVY_LOCK), so a scheduled
  // rehearsal waits for a promotion instead of loading the machine under its tests.
  const lock = process.env.NOLI_HEAVY_LOCK;
  if (lock && !process.env.NOLI_HEAVY_LOCK_HELD) {
    const held = NodeChildProcess.spawnSync(
      "flock",
      [lock, process.execPath, ...process.argv.slice(1)],
      { stdio: "inherit", env: { ...process.env, NOLI_HEAVY_LOCK_HELD: "1" } },
    );
    process.exit(held.status ?? 1);
  }
  const args = process.argv.slice(2);
  try {
    if (args[0] === "--rehearse") {
      await rehearse(args[1] ?? "latest");
    } else {
      const tag = args.find((arg) => !arg.startsWith("--"));
      const unknown = args.filter(
        (arg) => arg.startsWith("--") && arg !== "--no-promote" && arg !== "--promote-anyway",
      );
      if (tag === undefined || unknown.length > 0) {
        console.error(
          "usage: node scripts/upstream-sync.ts <vX.Y.Z> [--no-promote] [--promote-anyway]\n       node scripts/upstream-sync.ts --rehearse [<nightly tag>|latest]",
        );
        process.exit(2);
      }
      await syncStable(tag, {
        promote: !args.includes("--no-promote"),
        anyway: args.includes("--promote-anyway"),
      });
    }
  } catch (error) {
    console.error(`upstream-sync: ${error instanceof Error ? error.message : String(error)}`);
    process.exit(1);
  }
}
