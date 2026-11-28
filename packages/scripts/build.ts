// Builds each workspace package into a publishable directory, packages/<name>/dist:
// ESM JavaScript plus .d.ts compiled from the boundary-checked sources, the
// licences of anything bundled, the package's README and changelog when it has
// them, and a manifest whose exports point at the compiled files. The source
// manifests stay private and point at TypeScript, which is what the desktop
// consumes through `workspace:*`.
//
//   bun run packages:generate && bun packages/scripts/build.ts
import { cpSync, existsSync, mkdirSync, readdirSync, readFileSync, rmSync, statSync, writeFileSync } from "node:fs";
import { dirname, join, relative, resolve } from "node:path";
import ts from "typescript";
import { compilerOptions, packageDirs, sourceFiles } from "./boundary";

type Manifest = {
  name: string;
  version: string;
  description?: string;
  license?: string;
  exports?: Record<string, string>;
  dependencies?: Record<string, string>;
  peerDependencies?: Record<string, string>;
  peerDependenciesMeta?: Record<string, { optional?: boolean }>;
};

const here = dirname(new URL(import.meta.url).pathname);
const repo = resolve(here, "../..");
const globals = join(here, "runtime-globals.d.ts");
const read = (path: string) => JSON.parse(readFileSync(path, "utf8")) as Manifest;
const manifests = new Map(packageDirs.map(dir => [dir, read(join(dir, "package.json"))]));

export type Built = { name: string; version: string; dir: string };

/** Every non-TypeScript file shipped from src/ (licences, JSON data), relative to src/. */
function assets(src: string): string[] {
  const out: string[] = [];
  const walk = (dir: string) => {
    for (const entry of readdirSync(dir).sort()) {
      const path = join(dir, entry);
      if (entry.startsWith(".") || entry === "__fixtures__") continue;
      if (statSync(path).isDirectory()) walk(path);
      else if (!/\.tsx?$/.test(entry)) out.push(relative(src, path));
    }
  };
  walk(src);
  return out;
}

/** Exact version for a sibling workspace dependency, so a published package never carries `workspace:`. */
function pinned(dependencies: Record<string, string> | undefined): Record<string, string> | undefined {
  if (!dependencies) return undefined;
  const out: Record<string, string> = {};
  for (const [name, range] of Object.entries(dependencies)) {
    if (range.startsWith("workspace:")) {
      const sibling = [...manifests.values()].find(manifest => manifest.name === name);
      if (!sibling) throw new Error(`build: ${name} is not a workspace package`);
      out[name] = sibling.version;
    } else if (!/^\d+\.\d+\.\d+(-[0-9A-Za-z.-]+)?$/.test(range)) {
      throw new Error(`build: dependency ${name}@${range} must be pinned to an exact version`);
    } else {
      out[name] = range;
    }
  }
  return out;
}

function compile(dir: string, out: string, contractsTypes: string | null): void {
  const files = sourceFiles(dir);
  const options: ts.CompilerOptions = {
    ...compilerOptions,
    noEmit: false,
    declaration: true,
    outDir: out,
    rootDir: join(dir, "src"),
    newLine: ts.NewLineKind.LineFeed,
    // Sibling packages resolve to their compiled declarations, never their sources.
    ...(contractsTypes ? { paths: { "@melonsmasher/noli-contracts": [contractsTypes] } } : {}),
  };
  const program = ts.createProgram([...files, globals], options);
  const emitted = program.emit();
  const diagnostics = [...ts.getPreEmitDiagnostics(program), ...emitted.diagnostics];
  if (diagnostics.length > 0) {
    const host = { getCanonicalFileName: (f: string) => f, getCurrentDirectory: () => repo, getNewLine: () => "\n" };
    throw new Error(`build: ${relative(repo, dir)} does not compile\n${ts.formatDiagnostics(diagnostics, host)}`);
  }
}

/** Plain-text notices for every third-party licence bundled under src/. */
function notices(src: string): string | null {
  const licences = assets(src).filter(path => /(^|\/)LICENSE$/.test(path));
  if (licences.length === 0) return null;
  const parts = licences.map(path => {
    const where = dirname(path);
    return `${"=".repeat(78)}\n${where}/ (bundled)\n${"=".repeat(78)}\n\n${readFileSync(join(src, path), "utf8").trim()}\n`;
  });
  return `This package bundles third-party material under its own licence:\n\n${parts.join("\n")}`;
}

function contractsExtras(out: string): void {
  const schemas = join(out, "schemas");
  mkdirSync(schemas, { recursive: true });
  const protocol = join(repo, "protocol");
  for (const name of readdirSync(protocol).sort()) {
    if (name.endsWith(".schema.json") || name === "noli-capabilities.json") cpSync(join(protocol, name), join(schemas, name));
  }
}

export function buildPackage(dir: string, contractsTypes: string | null): Built {
  const manifest = manifests.get(dir)!;
  const src = join(dir, "src");
  const out = join(dir, "dist");
  rmSync(out, { recursive: true, force: true });
  mkdirSync(out, { recursive: true });
  compile(dir, out, contractsTypes);
  for (const asset of assets(src)) {
    mkdirSync(dirname(join(out, asset)), { recursive: true });
    cpSync(join(src, asset), join(out, asset));
  }
  const exports: Record<string, { types: string; default: string } | string> = {};
  for (const [subpath, target] of Object.entries(manifest.exports ?? {})) {
    const entry = target.replace(/^\.\/src\//, "./").replace(/\.ts$/, "");
    if (!existsSync(join(out, `${entry}.js`))) throw new Error(`build: ${manifest.name} export ${subpath} has no compiled ${entry}.js`);
    exports[subpath] = { types: `${entry}.d.ts`, default: `${entry}.js` };
  }
  if (manifest.name === "@melonsmasher/noli-contracts") {
    contractsExtras(out);
    exports["./schemas/*"] = "./schemas/*";
  }
  exports["./package.json"] = "./package.json";
  cpSync(join(repo, "LICENSE"), join(out, "LICENSE"));
  for (const doc of ["README.md", "CHANGELOG.md"]) if (existsSync(join(dir, doc))) cpSync(join(dir, doc), join(out, doc));
  const thirdParty = notices(src);
  if (thirdParty) writeFileSync(join(out, "THIRD_PARTY_NOTICES"), thirdParty);
  const published = {
    name: manifest.name,
    version: manifest.version,
    description: manifest.description,
    license: manifest.license,
    repository: { type: "git", url: "git+https://github.com/MelonSmasher/noli.git", directory: relative(repo, dir) },
    publishConfig: { access: "public", registry: "https://registry.npmjs.org/" },
    type: "module",
    sideEffects: false,
    exports,
    files: readdirSync(out).filter(name => name !== "package.json").sort(),
    dependencies: pinned(manifest.dependencies),
    peerDependencies: manifest.peerDependencies,
    peerDependenciesMeta: manifest.peerDependenciesMeta,
  };
  writeFileSync(join(out, "package.json"), `${JSON.stringify(published, null, 2)}\n`);
  return { name: manifest.name, version: manifest.version, dir: out };
}

/** Builds contracts first: presentation compiles against its declarations. */
export function buildAll(): Built[] {
  const contracts = packageDirs.find(dir => manifests.get(dir)!.name === "@melonsmasher/noli-contracts")!;
  const built = [buildPackage(contracts, null)];
  const contractsTypes = join(built[0]!.dir, "index.d.ts");
  for (const dir of packageDirs) if (dir !== contracts) built.push(buildPackage(dir, contractsTypes));
  return built;
}

if (import.meta.main) {
  for (const built of buildAll()) console.log(`build: ${built.name}@${built.version} -> ${relative(repo, built.dir)}`);
}
