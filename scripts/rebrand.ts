// oxlint-disable effecttsgo/node-builtin-import, effecttsgo/global-console -- A build-time script that rewrites a source tree.
// Gives a T3 Code tree Noli's identity, driven by a table (scripts/lib/rebrand-table.ts unless
// `--table` names another): removes the paths the fork drops, renames text and paths, and re-keys
// the translation catalogs. The same input tree always gives the same output tree.
//   node scripts/rebrand.ts <git work tree> [--table <module>] [--tools-root <installed checkout>]
// The tools root supplies gt and the formatter; without one, catalogs and formatting are skipped.
import * as NodeChildProcess from "node:child_process";
import * as NodeCrypto from "node:crypto";
import * as NodeFS from "node:fs";
import * as NodePath from "node:path";
import * as NodeURL from "node:url";
import * as NodeUtil from "node:util";
import * as NodeZlib from "node:zlib";

import * as NoliTable from "./lib/rebrand-table.ts";
import {
  BINARY_EXTENSIONS,
  CONTENT_RULES,
  type ContentRule,
  isOpaqueToken,
  OPAQUE_CANDIDATE,
  PROTECTED_TEXT,
  type RebrandTable,
  SEQUENCE_MARKER,
  SEQUENCE_SAFE_RULES,
  UNFORMATTED_PATHS,
} from "./lib/rebrand-table.ts";

/** The table a module path names, resolved from the working directory; Noli's own by default. */
export const loadRebrandTable = async (module: string | undefined): Promise<RebrandTable> =>
  module === undefined
    ? NoliTable
    : ((await import(NodeURL.pathToFileURL(NodePath.resolve(module)).href)) as RebrandTable);

const applyRules = (text: string, rules: ReadonlyArray<ContentRule>, path: string): string => {
  let result = text;
  for (const { pattern, replacement, onlyIn } of rules) {
    if (onlyIn !== undefined && !onlyIn.test(path)) continue;
    result = result.replace(pattern, replacement);
  }
  return result;
};

/** The rename one table gives. */
export const makeRebrand = (table: RebrandTable) => {
  const rules = [...(table.EXTRA_RULES ?? []), ...CONTENT_RULES];
  const sequenceSafeRules = [...rules.slice(0, -1), ...SEQUENCE_SAFE_RULES];

  /** Rewrites one text, leaving encoded data and protected text untouched. */
  const rebrandText = (text: string, path: string): string => {
    const textRules = SEQUENCE_MARKER.test(text) ? sequenceSafeRules : rules;
    const untouched = [
      ...[...text.matchAll(OPAQUE_CANDIDATE)].filter((match) => isOpaqueToken(match[0])),
      ...PROTECTED_TEXT.flatMap((pattern) => [...text.matchAll(pattern)]),
    ].toSorted((left, right) => left.index - right.index);
    let output = "";
    let cursor = 0;
    for (const match of untouched) {
      if (match.index < cursor) continue;
      output += applyRules(text.slice(cursor, match.index), textRules, path) + match[0];
      cursor = match.index + match[0].length;
    }
    return output + applyRules(text.slice(cursor), textRules, path);
  };

  /** A path's segments are renamed with the same rules as content, so imports stay resolvable. */
  const rebrandPath = (path: string): string =>
    path
      .split("/")
      .map((segment) => applyRules(segment, rules, path))
      .join("/");

  const isRemoved = (path: string) =>
    table.REMOVED_PATHS.some((removed) =>
      removed.endsWith("/") ? path.startsWith(removed) : path === removed,
    );
  const isKept = (path: string) => table.KEPT_PATHS.some((pattern) => pattern.test(path));

  /** Where a tracked file lands: a kept file stays put unless it follows its directory. */
  const renamedPath = (path: string): string => {
    if (!isKept(path)) return rebrandPath(path);
    if (!(table.KEPT_PATHS_FOLLOWING_DIRECTORY ?? []).some((pattern) => pattern.test(path))) {
      return path;
    }
    // The directories are renamed exactly as a sibling's are; the file name stays upstream's.
    const segments = path.split("/");
    const name = segments.pop() ?? "";
    return [...segments.map((segment) => applyRules(segment, rules, path)), name].join("/");
  };

  return { table, rebrandText, rebrandPath, renamedPath, isRemoved, isKept };
};
type Rebrand = ReturnType<typeof makeRebrand>;

const noliRebrand = makeRebrand(NoliTable);
export const { rebrandText, rebrandPath } = noliRebrand;

/**
 * A tracked file's text, gunzipped when it is a `.gz` (captured eval templates); undefined for
 * binary content.
 */
export const readTrackedText = (absolute: string, file: string): string | undefined => {
  const gzipped = file.endsWith(".gz");
  if (!gzipped && BINARY_EXTENSIONS[NodePath.extname(file).toLowerCase()] === true) return;
  const raw = NodeFS.readFileSync(absolute);
  const bytes = gzipped ? NodeZlib.gunzipSync(raw) : raw;
  return bytes.subarray(0, 8000).includes(0) ? undefined : bytes.toString("utf8");
};

const writeTrackedText = (absolute: string, file: string, text: string) =>
  NodeFS.writeFileSync(
    absolute,
    file.endsWith(".gz") ? NodeZlib.gzipSync(text, { level: 9 }) : text,
  );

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

const rebrandMessage = (rebrand: Rebrand, message: unknown, path: string): unknown =>
  JSON.parse(rebrand.rebrandText(JSON.stringify(message), path));

/** A message's identity for matching: adjacent text pieces joined, since JSX can split them. */
const messageIdentity = (message: unknown): string => {
  const join = (value: unknown): unknown => {
    if (!Array.isArray(value)) return value;
    const joined: Array<unknown> = [];
    for (const item of value.map(join)) {
      const last = joined.at(-1);
      if (typeof item === "string" && typeof last === "string")
        joined[joined.length - 1] = last + item;
      else joined.push(item);
    }
    return joined.length === 1 && typeof joined[0] === "string" ? joined[0] : joined;
  };
  return JSON.stringify(join(message));
};

/**
 * `gt generate` keys each message by a hash of its English text, so a renamed message gets a new
 * key and an English seed in every locale. Carry the old translation over, renamed.
 */
const rekeyCatalogs = (
  rebrand: Rebrand,
  tree: string,
  toolsRoot: string,
  app: RebrandTable["I18N_APPS"][number],
  before: Map<string, Catalog>,
) => {
  const appDir = NodePath.join(tree, app.dir);
  if (!NodeFS.existsSync(appDir)) return;
  // The tools root's gt, not the tree's, so every tree is re-keyed by the same tool.
  const gt = [
    NodePath.join(toolsRoot, "node_modules/.bin/gt"),
    NodePath.join(toolsRoot, "apps/web/node_modules/.bin/gt"),
  ].find((candidate) => NodeFS.existsSync(candidate));
  if (gt === undefined) throw new Error("rebrand: the gt CLI is not installed; run pnpm install");
  // gt resolves imports while it scans, so a tree with no install borrows the tools root's,
  // package by package; otherwise it finds fewer messages and the output depends on the machine.
  const borrowed = trackedFiles(tree)
    .filter((file) => file === "package.json" || file.endsWith("/package.json"))
    .map((file) => NodePath.dirname(file))
    .filter(
      (dir) =>
        !NodeFS.existsSync(NodePath.join(tree, dir, "node_modules")) &&
        NodeFS.existsSync(NodePath.join(toolsRoot, dir, "node_modules")),
    )
    .map((dir) => NodePath.join(tree, dir, "node_modules"));
  for (const link of borrowed) {
    NodeFS.symlinkSync(NodePath.join(toolsRoot, NodePath.relative(tree, link)), link);
  }
  try {
    NodeChildProcess.execFileSync(gt, ["generate"], { cwd: appDir, stdio: "pipe" });
  } finally {
    for (const link of borrowed) NodeFS.unlinkSync(link);
  }

  const catalogDir = NodePath.join(tree, app.catalogs);
  const after = readCatalogs(catalogDir);
  const oldSource = before.get("en.json") ?? {};
  const newSource = after.get("en.json") ?? {};
  const oldKeyByRenamedSource = new Map<string, string>();
  for (const [key, message] of Object.entries(oldSource)) {
    const renamed = messageIdentity(rebrandMessage(rebrand, message, app.catalogs));
    if (!oldKeyByRenamedSource.has(renamed)) oldKeyByRenamedSource.set(renamed, key);
  }
  for (const [name, catalog] of after) {
    if (name === "en.json") continue;
    const old = before.get(name) ?? {};
    for (const [key, message] of Object.entries(catalog)) {
      const source = newSource[key];
      const previousKey = key in old ? key : oldKeyByRenamedSource.get(messageIdentity(source));
      if (previousKey === undefined || !(previousKey in old)) continue;
      const translated = old[previousKey];
      // An entry still holding its English seed stays a seed of the new English text.
      if (NodeUtil.isDeepStrictEqual(translated, oldSource[previousKey])) continue;
      const renamed = rebrandMessage(rebrand, translated, NodePath.join(app.catalogs, name));
      if (!NodeUtil.isDeepStrictEqual(renamed, message)) catalog[key] = renamed;
    }
    NodeFS.writeFileSync(NodePath.join(catalogDir, name), `${JSON.stringify(catalog, null, 2)}\n`);
  }
};

const formatFiles = (tree: string, toolsRoot: string, files: Iterable<string>) => {
  const formatter = NodePath.join(toolsRoot, "node_modules/.bin/vp");
  const paths = [...files]
    .filter((file) => !UNFORMATTED_PATHS.some((pattern) => pattern.test(file)))
    .toSorted()
    .map((file) => NodePath.join(tree, file));
  for (let start = 0; start < paths.length; start += 400) {
    NodeChildProcess.execFileSync(
      formatter,
      ["fmt", "--no-error-on-unmatched-pattern", ...paths.slice(start, start + 400)],
      { cwd: toolsRoot, stdio: "pipe", maxBuffer: 1 << 26 },
    );
  }
};

export const rebrandTree = (
  tree: string,
  options: { readonly rebrand?: Rebrand; readonly toolsRoot?: string | undefined } = {},
) => {
  const { rebrand = noliRebrand, toolsRoot } = options;
  const { table, rebrandText, renamedPath, isRemoved, isKept } = rebrand;
  const files = trackedFiles(tree);
  const catalogsBefore = new Map(
    table.I18N_APPS.map((app) => [app.dir, readCatalogs(NodePath.join(tree, app.catalogs))]),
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
  const rewritten = new Set<string>();
  for (const file of remaining) {
    if (isKept(file) || table.I18N_APPS.some((app) => file.startsWith(`${app.catalogs}/`))) {
      continue;
    }
    const absolute = NodePath.join(tree, file);
    const stat = NodeFS.lstatSync(absolute, { throwIfNoEntry: false });
    if (stat === undefined || !stat.isFile()) continue;
    const text = readTrackedText(absolute, file);
    if (text === undefined) continue;
    const renamed = rebrandText(text, file);
    if (renamed === text) continue;
    writeTrackedText(absolute, file, renamed);
    if (!file.endsWith(".gz")) rewritten.add(file);
  }

  const moves = remaining
    .map((file) => [file, renamedPath(file)] as const)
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
  for (const [from, to] of moves) if (rewritten.delete(from)) rewritten.add(to);

  // Renamed text changes line lengths, so every rewritten file is formatted, and both sides of
  // every merge (renamed upstream and the fork) are formatted the same way. This checkout's
  // config does it, because a renamed upstream tree cannot load its own. Sources are formatted
  // before the catalogs are generated: formatting can move whitespace inside a message.
  if (toolsRoot !== undefined) {
    formatFiles(tree, toolsRoot, rewritten);
    for (const app of table.I18N_APPS) {
      rekeyCatalogs(rebrand, tree, toolsRoot, app, catalogsBefore.get(app.dir) ?? new Map());
      formatFiles(
        tree,
        toolsRoot,
        NodeFS.readdirSync(NodePath.join(tree, app.catalogs)).map(
          (name) => `${app.catalogs}/${name}`,
        ),
      );
    }
  }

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
};

if (import.meta.main) {
  const { positionals, values } = NodeUtil.parseArgs({
    allowPositionals: true,
    options: { table: { type: "string" }, "tools-root": { type: "string" } },
  });
  const [tree] = positionals;
  if (tree === undefined || positionals.length > 1) {
    console.error(
      "usage: node scripts/rebrand.ts <git work tree> [--table <module>] [--tools-root <dir>]",
    );
    process.exit(2);
  }
  const toolsRoot = values["tools-root"];
  rebrandTree(NodePath.resolve(tree), {
    rebrand: makeRebrand(await loadRebrandTable(values.table)),
    toolsRoot: toolsRoot === undefined ? undefined : NodePath.resolve(toolsRoot),
  });
}
