// Boundary check for the shared packages: their code must run unchanged in
// the Svelte/Tauri desktop, in Bun tests and under Metro/Hermes on mobile.
//
// 1. Type-check every shipped source file against ES2023 plus the small set of
//    globals in runtime-globals.d.ts. Any DOM, Node or Bun global
//    (`document`, `window`, `navigator`, `File`, `localStorage`, `fetch`,
//    timers, `process`, `Buffer`, `Bun`, ...) is an undeclared name.
// 2. Walk every module specifier: relative imports stay inside the package;
//    bare imports must be declared dependencies; `svelte`, `@tauri-apps/*`,
//    `$lib`, `node:*`, Node built-ins and `bun` are rejected by name.
//    Optional peer dependencies may only be imported as types.
// 3. Reject top-level await, `import.meta` and `require`, which Metro/Hermes
//    bundles cannot evaluate.
//
//   bun packages/scripts/boundary.ts          # check both packages; exit 1 on any violation
import { builtinModules } from "node:module";
import { readdirSync, readFileSync, statSync } from "node:fs";
import { dirname, join, relative, resolve, sep } from "node:path";
import { fileURLToPath } from "node:url";
import ts from "typescript";

export type Violation = { file: string; line: number; message: string };
export type BoundaryInput = {
  /** Package directory; relative imports must resolve inside it. */
  root: string;
  /** Files to check (absolute). */
  files: string[];
  /** Bare specifiers the code may import at runtime. */
  dependencies: string[];
  /** Bare specifiers the code may import with `import type` only. */
  typeOnly?: string[];
};

const here = dirname(fileURLToPath(import.meta.url));
const globals = join(here, "runtime-globals.d.ts");
const nodeBuiltins = new Set(builtinModules.flatMap(name => [name, name.split("/")[0]!]));

export const compilerOptions: ts.CompilerOptions = {
  target: ts.ScriptTarget.ES2022,
  module: ts.ModuleKind.ESNext,
  moduleResolution: ts.ModuleResolutionKind.Bundler,
  lib: ["lib.es2023.d.ts"],
  types: [],
  strict: true,
  noUncheckedIndexedAccess: true,
  isolatedModules: true,
  verbatimModuleSyntax: true,
  resolveJsonModule: true,
  skipLibCheck: true,
  noEmit: true,
};

/** Why `specifier` may not appear in package code, or null when it may. */
function forbidden(specifier: string): string | null {
  if (specifier === "svelte" || specifier.startsWith("svelte/")) return "imports Svelte";
  if (specifier.startsWith("@tauri-apps/")) return "imports Tauri";
  if (specifier === "$lib" || specifier.startsWith("$lib/") || specifier.startsWith("$app/")) return "uses a SvelteKit alias";
  if (specifier.startsWith("node:") || nodeBuiltins.has(specifier) || nodeBuiltins.has(specifier.split("/")[0]!)) return "imports a Node built-in";
  if (specifier === "bun" || specifier.startsWith("bun:")) return "imports Bun";
  return null;
}

function topLevel(node: ts.Node): boolean {
  for (let parent = node.parent; parent; parent = parent.parent) {
    if (ts.isFunctionLike(parent) || ts.isClassStaticBlockDeclaration(parent)) return false;
  }
  return true;
}

export function checkBoundary(input: BoundaryInput): Violation[] {
  const violations: Violation[] = [];
  const root = resolve(input.root);
  const files = input.files.map(file => resolve(file));
  const at = (source: ts.SourceFile, position: number, message: string) => {
    violations.push({ file: relative(root, source.fileName), line: source.getLineAndCharacterOfPosition(position).line + 1, message });
  };
  const program = ts.createProgram([...files, globals], compilerOptions);
  const checked = new Set(files);
  for (const diagnostic of ts.getPreEmitDiagnostics(program)) {
    const source = diagnostic.file;
    if (source && !checked.has(resolve(source.fileName))) continue;
    const message = ts.flattenDiagnosticMessageText(diagnostic.messageText, "\n");
    if (source) at(source, diagnostic.start ?? 0, message);
    else violations.push({ file: "", line: 0, message });
  }
  const runtime = new Set(input.dependencies);
  const types = new Set(input.typeOnly ?? []);
  for (const file of files) {
    const source = program.getSourceFile(file);
    if (!source) {
      violations.push({ file: relative(root, file), line: 0, message: "is not a TypeScript source the compiler could read" });
      continue;
    }
    const specifier = (node: ts.Node, text: string, typeOnly: boolean) => {
      if (text.startsWith(".")) {
        const target = resolve(dirname(file), text);
        if (target !== root && !target.startsWith(root + sep)) at(source, node.getStart(source), `imports "${text}" from outside the package`);
        return;
      }
      const reason = forbidden(text);
      if (reason) return at(source, node.getStart(source), `${reason}: "${text}"`);
      const name = text.startsWith("@") ? text.split("/").slice(0, 2).join("/") : text.split("/")[0]!;
      if (runtime.has(name)) return;
      if (types.has(name)) {
        if (!typeOnly) at(source, node.getStart(source), `imports optional peer "${text}" at runtime; use \`import type\``);
        return;
      }
      at(source, node.getStart(source), `imports undeclared dependency "${text}"`);
    };
    const visit = (node: ts.Node): void => {
      if ((ts.isImportDeclaration(node) || ts.isExportDeclaration(node)) && node.moduleSpecifier && ts.isStringLiteral(node.moduleSpecifier)) {
        // Only `import type` / `export type` declarations are erased. Under
        // verbatimModuleSyntax `import { type X } from "m"` and `import {} from "m"`
        // still emit `import "m"`, so they count as runtime imports.
        const typeOnly = ts.isImportDeclaration(node) ? !!node.importClause?.isTypeOnly : node.isTypeOnly;
        specifier(node.moduleSpecifier, node.moduleSpecifier.text, typeOnly);
      } else if (ts.isImportTypeNode(node) && ts.isLiteralTypeNode(node.argument) && ts.isStringLiteral(node.argument.literal)) {
        specifier(node.argument, node.argument.literal.text, true);
      } else if (ts.isCallExpression(node) && node.expression.kind === ts.SyntaxKind.ImportKeyword) {
        const [argument] = node.arguments;
        if (argument && ts.isStringLiteralLike(argument)) specifier(argument, argument.text, false);
        else at(source, node.getStart(source), "uses a dynamic import with a computed specifier");
      } else if (ts.isCallExpression(node) && ts.isIdentifier(node.expression) && node.expression.text === "require") {
        at(source, node.getStart(source), "uses require(); packages are ESM only");
      } else if (ts.isMetaProperty(node) && node.keywordToken === ts.SyntaxKind.ImportKeyword) {
        at(source, node.getStart(source), "uses import.meta, which Metro/Hermes cannot evaluate");
      } else if (ts.isAwaitExpression(node) && topLevel(node)) {
        at(source, node.getStart(source), "uses top-level await, which Metro/Hermes cannot evaluate");
      } else if (ts.isForOfStatement(node) && node.awaitModifier && topLevel(node)) {
        at(source, node.getStart(source), "uses top-level for await, which Metro/Hermes cannot evaluate");
      }
      ts.forEachChild(node, visit);
    };
    visit(source);
  }
  return violations;
}

/** Shipped source files of a package: everything under src/ except tests and test fixtures. */
export function sourceFiles(packageDir: string): string[] {
  const out: string[] = [];
  const walk = (dir: string) => {
    for (const entry of readdirSync(dir).sort()) {
      const path = join(dir, entry);
      if (statSync(path).isDirectory()) {
        if (entry !== "__fixtures__") walk(path);
      } else if (/\.tsx?$/.test(entry) && !/\.test\.tsx?$/.test(entry) && !entry.endsWith(".d.ts")) {
        out.push(path);
      }
    }
  };
  walk(join(packageDir, "src"));
  return out;
}

/** The boundary input for a workspace package, from its own manifest. */
export function packageBoundary(packageDir: string): BoundaryInput {
  const manifest = JSON.parse(readFileSync(join(packageDir, "package.json"), "utf8")) as {
    dependencies?: Record<string, string>;
    peerDependencies?: Record<string, string>;
    peerDependenciesMeta?: Record<string, { optional?: boolean }>;
  };
  const peers = Object.keys(manifest.peerDependencies ?? {});
  const optional = peers.filter(name => manifest.peerDependenciesMeta?.[name]?.optional);
  return {
    root: packageDir,
    files: sourceFiles(packageDir),
    dependencies: [...Object.keys(manifest.dependencies ?? {}), ...peers.filter(name => !optional.includes(name))],
    typeOnly: optional,
  };
}

export const packageDirs = ["contracts", "presentation"].map(name => resolve(here, "..", name));

if (import.meta.main) {
  let failed = false;
  for (const dir of packageDirs) {
    const violations = checkBoundary(packageBoundary(dir));
    const name = relative(resolve(here, "../.."), dir);
    if (violations.length === 0) {
      console.log(`boundary: ${name} ok`);
      continue;
    }
    failed = true;
    for (const v of violations) console.error(`${name}/${v.file}:${v.line}: ${v.message}`);
  }
  if (failed) process.exit(1);
}
