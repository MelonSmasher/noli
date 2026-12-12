// @effect-diagnostics nodeBuiltinImport:off globalConsole:off - A build-time script that rewrites a source tree.
// Gives a T3 Code tree Noli's identity (`node scripts/rebrand.ts <git work tree>`), driven by
// scripts/lib/rebrand-table.ts: removes the paths the fork drops, renames text and paths, and
// re-keys the translation catalogs. The same input tree always gives the same output tree.
import * as NodeChildProcess from "node:child_process";
import * as NodeCrypto from "node:crypto";
import * as NodeFS from "node:fs";
import * as NodePath from "node:path";
import * as NodeUtil from "node:util";

import {
  BINARY_EXTENSIONS,
  CONTENT_RULES,
  type ContentRule,
  I18N_APPS,
  isOpaqueToken,
  KEPT_PATHS,
  OPAQUE_CANDIDATE,
  PROTECTED_TEXT,
  REMOVED_PATHS,
  SEQUENCE_MARKER,
  SEQUENCE_SAFE_RULES,
} from "./lib/rebrand-table.ts";

const TOOLS_ROOT = NodePath.resolve(import.meta.dirname, "..");

const applyRules = (text: string, rules: ReadonlyArray<ContentRule>, path: string): string => {
  let result = text;
  for (const { pattern, replacement, onlyIn } of rules) {
    if (onlyIn !== undefined && !onlyIn.test(path)) continue;
    result = result.replace(pattern, replacement);
  }
  return result;
};

/** Rewrites one text, leaving encoded data and protected text untouched. */
export const rebrandText = (text: string, path: string): string => {
  const rules = SEQUENCE_MARKER.test(text)
    ? [...CONTENT_RULES.slice(0, -1), ...SEQUENCE_SAFE_RULES]
    : CONTENT_RULES;
  const untouched = [
    ...[...text.matchAll(OPAQUE_CANDIDATE)].filter((match) => isOpaqueToken(match[0])),
    ...PROTECTED_TEXT.flatMap((pattern) => [...text.matchAll(pattern)]),
  ].toSorted((left, right) => left.index - right.index);
  let output = "";
  let cursor = 0;
  for (const match of untouched) {
    if (match.index < cursor) continue;
    output += applyRules(text.slice(cursor, match.index), rules, path) + match[0];
    cursor = match.index + match[0].length;
  }
  return output + applyRules(text.slice(cursor), rules, path);
};

/** A path's segments are renamed with the same rules as content, so imports stay resolvable. */
export const rebrandPath = (path: string): string =>
  path
    .split("/")
    .map((segment) => applyRules(segment, CONTENT_RULES, path))
    .join("/");

const isRemoved = (path: string) =>
  REMOVED_PATHS.some((removed) =>
    removed.endsWith("/") ? path.startsWith(removed) : path === removed,
  );
const isKept = (path: string) => KEPT_PATHS.some((pattern) => pattern.test(path));

const trackedFiles = (tree: string) =>
  NodeChildProcess.execFileSync("git", ["-C", tree, "ls-files", "-z"], {
    encoding: "utf8",
    maxBuffer: 1 << 28,
  })
    .split("\0")
    .filter(Boolean)
    .toSorted();

type Catalog = Record<string, unknown>;
const readCatalogs = (dir: string): Map<string, Catalog> =>
  new Map(
    NodeFS.existsSync(dir)
      ? NodeFS.readdirSync(dir)
          .filter((name) => name.endsWith(".json"))
          .toSorted()
          .map((name) => [
            name,
            JSON.parse(NodeFS.readFileSync(NodePath.join(dir, name), "utf8")) as Catalog,
          ])
      : [],
  );

const rebrandMessage = (message: unknown, path: string): unknown =>
  JSON.parse(rebrandText(JSON.stringify(message), path));

/**
 * `gt generate` keys each message by a hash of its English text, so a renamed message gets a new
 * key and an English seed in every locale. Carry the old translation over, renamed.
 */
const rekeyCatalogs = (
  tree: string,
  app: (typeof I18N_APPS)[number],
  before: Map<string, Catalog>,
) => {
  const appDir = NodePath.join(tree, app.dir);
  if (!NodeFS.existsSync(appDir)) return;
  // This checkout's gt, not the tree's, so every tree is re-keyed by the same tool.
  const gt = NodePath.join(TOOLS_ROOT, "apps/web/node_modules/.bin/gt");
  if (!NodeFS.existsSync(gt))
    throw new Error("rebrand: the gt CLI is not installed; run pnpm install");
  NodeChildProcess.execFileSync(gt, ["generate"], { cwd: appDir, stdio: "pipe" });

  const catalogDir = NodePath.join(tree, app.catalogs);
  const after = readCatalogs(catalogDir);
  const oldSource = before.get("en.json") ?? {};
  const newSource = after.get("en.json") ?? {};
  const oldKeyByRenamedSource = new Map<string, string>();
  for (const [key, message] of Object.entries(oldSource)) {
    const renamed = JSON.stringify(rebrandMessage(message, app.catalogs));
    if (!oldKeyByRenamedSource.has(renamed)) oldKeyByRenamedSource.set(renamed, key);
  }
  for (const [name, catalog] of after) {
    if (name === "en.json") continue;
    const old = before.get(name) ?? {};
    for (const [key, message] of Object.entries(catalog)) {
      const source = newSource[key];
      const previousKey = key in old ? key : oldKeyByRenamedSource.get(JSON.stringify(source));
      if (previousKey === undefined || !(previousKey in old)) continue;
      const translated = old[previousKey];
      // An entry still holding its English seed stays a seed of the new English text.
      if (NodeUtil.isDeepStrictEqual(translated, oldSource[previousKey])) continue;
      const renamed = rebrandMessage(translated, NodePath.join(app.catalogs, name));
      if (!NodeUtil.isDeepStrictEqual(renamed, message)) catalog[key] = renamed;
    }
    NodeFS.writeFileSync(NodePath.join(catalogDir, name), `${JSON.stringify(catalog, null, 2)}\n`);
  }
  // Formatted with this checkout's tools and config, so a tree with no install of its own works.
  const formatter = NodePath.join(TOOLS_ROOT, "node_modules/.bin/vp");
  NodeChildProcess.execFileSync(formatter, ["fmt", NodePath.resolve(catalogDir)], {
    cwd: TOOLS_ROOT,
    stdio: "pipe",
  });
};

export const rebrandTree = (tree: string) => {
  const files = trackedFiles(tree);
  const catalogsBefore = new Map(
    I18N_APPS.map((app) => [app.dir, readCatalogs(NodePath.join(tree, app.catalogs))]),
  );

  const pruneEmptyParents = (file: string) => {
    let dir = NodePath.dirname(NodePath.join(tree, file));
    while (
      dir.startsWith(tree) &&
      dir !== tree &&
      NodeFS.existsSync(dir) &&
      NodeFS.readdirSync(dir).length === 0
    ) {
      NodeFS.rmdirSync(dir);
      dir = NodePath.dirname(dir);
    }
  };
  for (const file of files) {
    if (!isRemoved(file)) continue;
    NodeFS.rmSync(NodePath.join(tree, file), { force: true });
    pruneEmptyParents(file);
  }

  const remaining = files.filter((file) => !isRemoved(file));
  for (const file of remaining) {
    if (isKept(file) || I18N_APPS.some((app) => file.startsWith(`${app.catalogs}/`))) continue;
    const absolute = NodePath.join(tree, file);
    const stat = NodeFS.lstatSync(absolute, { throwIfNoEntry: false });
    if (stat === undefined || !stat.isFile()) continue;
    const bytes = NodeFS.readFileSync(absolute);
    const binary =
      BINARY_EXTENSIONS[NodePath.extname(file).toLowerCase()] === true ||
      bytes.subarray(0, 8000).includes(0);
    if (binary) continue;
    const text = bytes.toString("utf8");
    const renamed = rebrandText(text, file);
    if (renamed !== text) NodeFS.writeFileSync(absolute, renamed);
  }

  const moves = remaining
    .filter((file) => !isKept(file))
    .map((file) => [file, rebrandPath(file)] as const)
    .filter(([from, to]) => from !== to);
  const targets = new Set(remaining);
  for (const [from, to] of moves) {
    if (targets.has(to)) throw new Error(`rebrand: ${from} would replace ${to}`);
    targets.add(to);
  }
  for (const [from, to] of moves) {
    NodeFS.mkdirSync(NodePath.dirname(NodePath.join(tree, to)), { recursive: true });
    NodeFS.renameSync(NodePath.join(tree, from), NodePath.join(tree, to));
  }
  for (const [from] of moves) pruneEmptyParents(from);

  // pnpm pins the pnpmfile by checksum, and the rules rewrite its comments.
  const pnpmfile = NodePath.join(tree, ".pnpmfile.cjs");
  const lockfile = NodePath.join(tree, "pnpm-lock.yaml");
  if (NodeFS.existsSync(pnpmfile) && NodeFS.existsSync(lockfile)) {
    const digest = NodeCrypto.createHash("sha256")
      .update(NodeFS.readFileSync(pnpmfile))
      .digest("base64");
    const lock = NodeFS.readFileSync(lockfile, "utf8");
    NodeFS.writeFileSync(
      lockfile,
      lock.replace(/^pnpmfileChecksum: sha256-\S+$/m, `pnpmfileChecksum: sha256-${digest}`),
    );
  }

  for (const app of I18N_APPS) rekeyCatalogs(tree, app, catalogsBefore.get(app.dir) ?? new Map());
};

if (import.meta.main) {
  const tree = process.argv[2];
  if (tree === undefined) {
    console.error("usage: node scripts/rebrand.ts <git work tree>");
    process.exit(2);
  }
  rebrandTree(NodePath.resolve(tree));
}
