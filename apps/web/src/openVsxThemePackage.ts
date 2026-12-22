import { checkZipDirectory } from "@noli/client-runtime/zip/directory";
import { isZipError } from "@noli/client-runtime/zip/error";
import { isConvertedSelector, tokenRuleSelectors } from "@noli/shared/vscodeSyntaxScopes";
import { parse, type ParseError } from "jsonc-parser";
import { SaxesParser } from "saxes";

import { OpenVsxError, isOpenVsxError, type OpenVsxErrorCode } from "./openVsxRegistry";

// Runs in the package worker: no DOM, no GT, no theme library. It reads only the
// manifest, the contributed color themes, their includes and their TextMate files.

export const THEME_PACKAGE_LIMITS = {
  packageBytes: 20 * 1024 * 1024,
  entries: 5_000,
  pathLength: 1_024,
  fileBytes: 512 * 1024,
  inflatedBytes: 8 * 1024 * 1024,
  compressionRatio: 200,
  themes: 40,
  includeDepth: 8,
  themeFiles: 320,
  colors: 2_000,
  colorLength: 128,
  rulesPerFile: 2_000,
  rules: 50_000,
  plistDepth: 64,
} as const;

/** The release the user picked; the packaged manifest must name the same one. */
export type ExpectedThemePackage = Readonly<{
  namespace: string;
  name: string;
  version: string;
  license: string;
}>;

export type TokenColorRule = Readonly<{
  scope: ReadonlyArray<string>;
  settings: Readonly<{ foreground?: string; fontStyle?: string }>;
}>;

/** One contributed color theme, resolved and reduced to what the converter reads. */
export type PackagedTheme = Readonly<{
  label: string | null;
  uiTheme: string | null;
  sourcePath: string;
  colors: Readonly<Record<string, string>>;
  tokenColors: ReadonlyArray<TokenColorRule>;
}>;

type ZipEntry = Readonly<{
  name: Uint8Array;
  method: number;
  compressedSize: number;
  size: number;
  localOffset: number;
}>;

/** `height` counts this file and its include chain, so a cached chain still obeys the depth limit. */
type ResolvedTheme = {
  colors: Record<string, string>;
  tokenColors: TokenColorRule[];
  height: number;
};

type ReadBudget = { inflated: number; files: number };

function fail(code: OpenVsxErrorCode, detail?: string): never {
  throw new OpenVsxError(detail === undefined ? { code } : { code, detail });
}

function isRecord(value: unknown): value is Record<string, unknown> {
  return typeof value === "object" && value !== null && !Array.isArray(value);
}

const utf8 = new TextDecoder("utf-8", { fatal: true });

/** A relative path inside `extension/`, or a refusal. VS Code resolves theme paths the same way. */
export function normalizePackagePath(path: string, relativeTo = "extension/"): string {
  if (
    path.length === 0 ||
    path.length > THEME_PACKAGE_LIMITS.pathLength ||
    path.includes("\0") ||
    path.startsWith("/") ||
    path.startsWith("\\") ||
    /^[a-z][a-z0-9+.-]*:/i.test(path)
  ) {
    fail("archive-unsafe", path);
  }
  const segments = relativeTo.split("/").slice(0, -1);
  for (const segment of path.replaceAll("\\", "/").split("/")) {
    if (!segment || segment === ".") continue;
    if (segment === "..") {
      if (segments.length <= 1) fail("archive-unsafe", path);
      segments.pop();
      continue;
    }
    segments.push(segment);
  }
  if (segments[0] !== "extension") fail("archive-unsafe", path);
  return segments.join("/");
}

function isSafeArchiveName(name: string): boolean {
  if (name.length > THEME_PACKAGE_LIMITS.pathLength || /[\0\\]/.test(name)) return false;
  const segments = name.split("/");
  return (
    !segments[0]?.includes(":") &&
    segments.every((segment) => segment !== "" && segment !== "." && segment !== "..")
  );
}

/**
 * Indexes the central directory without inflating anything. Encrypted, ZIP64,
 * traversing and duplicate names are refused: two entries for one path would
 * let the archive show one file to Noli and another to an unpacker.
 */
export function indexThemePackage(bytes: Uint8Array<ArrayBuffer>): ReadonlyMap<string, ZipEntry> {
  if (bytes.byteLength > THEME_PACKAGE_LIMITS.packageBytes) fail("package-too-large");
  const buffer =
    bytes.byteOffset === 0 && bytes.byteLength === bytes.buffer.byteLength
      ? bytes.buffer
      : bytes.slice().buffer;
  try {
    if (checkZipDirectory(buffer, THEME_PACKAGE_LIMITS.entries).encrypted) fail("archive-unsafe");
  } catch (cause) {
    if (isOpenVsxError(cause)) throw cause;
    if (isZipError(cause)) {
      fail(
        cause.code === "archive-too-many-entries" || cause.code === "archive-path-too-long"
          ? "archive-unsafe"
          : "archive-unreadable",
        cause.code,
      );
    }
    throw cause;
  }

  const view = new DataView(buffer);
  let end = buffer.byteLength - 22;
  while (end >= 0 && view.getUint32(end, true) !== 0x06054b50) end -= 1;
  if (end < 0) fail("archive-unreadable");
  const directorySize = view.getUint32(end + 12, true);
  const directoryOffset = view.getUint32(end + 16, true);
  if (directorySize === 0xffffffff || directoryOffset === 0xffffffff) {
    fail("archive-unreadable", "zip64");
  }
  // The shared check walked the records just before the end record; index exactly those.
  if (directoryOffset + directorySize !== end) fail("archive-unsafe", "directory offset");

  const entries = new Map<string, ZipEntry>();
  const folded = new Set<string>();
  let records = 0;
  for (let offset = directoryOffset; offset < end;) {
    if (
      offset + 46 > end ||
      view.getUint32(offset, true) !== 0x02014b50 ||
      ++records > THEME_PACKAGE_LIMITS.entries
    ) {
      fail("archive-unsafe", "directory record");
    }
    const flags = view.getUint16(offset + 8, true);
    const method = view.getUint16(offset + 10, true);
    const compressedSize = view.getUint32(offset + 20, true);
    const size = view.getUint32(offset + 24, true);
    const nameLength = view.getUint16(offset + 28, true);
    const extraLength = view.getUint16(offset + 30, true);
    const commentLength = view.getUint16(offset + 32, true);
    const localOffset = view.getUint32(offset + 42, true);
    if (offset + 46 + nameLength + extraLength + commentLength > end) {
      fail("archive-unsafe", "directory record");
    }
    const nameBytes = new Uint8Array(buffer, offset + 46, nameLength);
    offset += 46 + nameLength + extraLength + commentLength;
    if ((flags & 1) !== 0) fail("archive-unsafe", "encrypted");
    if (compressedSize === 0xffffffff || size === 0xffffffff || localOffset === 0xffffffff) {
      fail("archive-unreadable", "zip64");
    }
    let name: string;
    try {
      name = utf8.decode(nameBytes);
    } catch {
      fail("archive-unsafe", "name encoding");
    }
    if (name.endsWith("/")) continue;
    if (!isSafeArchiveName(name)) fail("archive-unsafe", name);
    const key = name.toLowerCase();
    if (folded.has(key)) fail("archive-unsafe", `duplicate ${name}`);
    folded.add(key);
    entries.set(name, { name: nameBytes, method, compressedSize, size, localOffset });
  }
  return entries;
}

async function inflateRaw(
  data: Uint8Array<ArrayBuffer>,
  limit: number,
  signal: AbortSignal | undefined,
): Promise<Uint8Array> {
  const reader = new Blob([data])
    .stream()
    .pipeThrough(new DecompressionStream("deflate-raw"))
    .getReader();
  const chunks: Uint8Array[] = [];
  let length = 0;
  try {
    while (true) {
      signal?.throwIfAborted();
      const { done, value } = await reader.read();
      if (done) break;
      length += value.byteLength;
      if (length > limit) fail("archive-too-large");
      chunks.push(value);
    }
  } catch (cause) {
    if (isOpenVsxError(cause) || signal?.aborted) throw cause;
    fail("archive-unreadable", "deflate");
  } finally {
    await reader.cancel().catch(() => undefined);
  }
  const output = new Uint8Array(length);
  let offset = 0;
  for (const chunk of chunks) {
    output.set(chunk, offset);
    offset += chunk.byteLength;
  }
  return output;
}

/** Inflates one entry, bounded by its declared size, the per-file cap and the package budget. */
async function readEntryText(
  bytes: Uint8Array<ArrayBuffer>,
  entries: ReadonlyMap<string, ZipEntry>,
  path: string,
  budget: ReadBudget,
  signal: AbortSignal | undefined,
): Promise<string> {
  const entry = entries.get(path);
  if (!entry) fail(path === "extension/package.json" ? "manifest-missing" : "theme-invalid", path);
  if (entry.size > THEME_PACKAGE_LIMITS.fileBytes) fail("archive-too-large", path);
  if (
    entry.size > 0 &&
    (entry.compressedSize === 0 ||
      entry.size / entry.compressedSize > THEME_PACKAGE_LIMITS.compressionRatio)
  ) {
    fail("archive-unsafe", `ratio ${path}`);
  }
  budget.inflated += entry.size;
  if (budget.inflated > THEME_PACKAGE_LIMITS.inflatedBytes) fail("archive-too-large");

  const view = new DataView(bytes.buffer, bytes.byteOffset, bytes.byteLength);
  const local = entry.localOffset;
  if (local + 30 > bytes.byteLength || view.getUint32(local, true) !== 0x04034b50) {
    fail("archive-unreadable", path);
  }
  const nameLength = view.getUint16(local + 26, true);
  const extraLength = view.getUint16(local + 28, true);
  const localName = bytes.subarray(local + 30, local + 30 + nameLength);
  if (
    localName.byteLength !== entry.name.byteLength ||
    localName.some((byte, index) => byte !== entry.name[index])
  ) {
    fail("archive-unsafe", `local name ${path}`);
  }
  const start = local + 30 + nameLength + extraLength;
  if (start + entry.compressedSize > bytes.byteLength) fail("archive-unreadable", path);
  const data = bytes.subarray(start, start + entry.compressedSize);

  let content: Uint8Array;
  if (entry.method === 0) {
    if (entry.compressedSize !== entry.size) fail("archive-unreadable", path);
    content = data;
  } else if (entry.method === 8) {
    content = await inflateRaw(data, entry.size, signal);
    if (content.byteLength !== entry.size) fail("archive-unreadable", path);
  } else {
    fail("archive-unreadable", `method ${entry.method}`);
  }
  // VS Code reads theme files as UTF-8 and drops a leading byte-order mark.
  return new TextDecoder().decode(content);
}

function parseJsoncObject(source: string, path: string): Record<string, unknown> {
  const errors: ParseError[] = [];
  const value: unknown = parse(source, errors, { allowTrailingComma: true });
  if (errors.length > 0 || !isRecord(value)) fail("theme-invalid", path);
  return value;
}

/** A TextMate `.tmTheme` property list, parsed without a DOM so it can run in the worker. */
export function parsePlist(source: string, path: string): unknown {
  type Frame =
    | { kind: "dict"; value: Record<string, unknown>; key: string | null }
    | { kind: "array"; value: unknown[] };
  const parser = new SaxesParser();
  const stack: Frame[] = [];
  let root: unknown;
  let text: string | null = null;
  let done = false;

  const add = (value: unknown) => {
    const top = stack.at(-1);
    if (!top) {
      if (done) fail("theme-invalid", path);
      root = value;
      done = true;
      return;
    }
    if (top.kind === "array") {
      top.value.push(value);
      return;
    }
    if (top.key === null) fail("theme-invalid", path);
    // A plist key is data; it never reaches an object's prototype.
    if (top.key !== "__proto__") top.value[top.key] = value;
    top.key = null;
  };

  parser.on("doctype", () => undefined);
  parser.on("opentag", (tag) => {
    switch (tag.name) {
      case "plist":
        return;
      case "dict":
      case "array":
        if (stack.length >= THEME_PACKAGE_LIMITS.plistDepth) fail("theme-invalid", path);
        stack.push(
          tag.name === "dict"
            ? { kind: "dict", value: {}, key: null }
            : { kind: "array", value: [] },
        );
        return;
      case "key":
      case "string":
      case "integer":
      case "real":
      case "date":
      case "data":
        text = "";
        return;
      case "true":
      case "false":
        return;
      default:
        fail("theme-invalid", path);
    }
  });
  const collect = (chunk: string) => {
    if (text !== null) text += chunk;
  };
  parser.on("text", collect);
  parser.on("cdata", collect);
  parser.on("closetag", (tag) => {
    const value = text ?? "";
    text = null;
    switch (tag.name) {
      case "dict":
      case "array": {
        const frame = stack.pop();
        if (!frame) fail("theme-invalid", path);
        add(frame.value);
        return;
      }
      case "key": {
        const top = stack.at(-1);
        if (top?.kind !== "dict" || top.key !== null) fail("theme-invalid", path);
        top.key = value;
        return;
      }
      case "integer":
      case "real":
        add(Number(value));
        return;
      case "true":
        add(true);
        return;
      case "false":
        add(false);
        return;
      case "plist":
        return;
      default:
        add(value);
    }
  });
  try {
    parser.write(source).close();
  } catch (cause) {
    if (isOpenVsxError(cause)) throw cause;
    fail("theme-invalid", path);
  }
  if (!done || stack.length > 0) fail("theme-invalid", path);
  return root;
}

function color(value: unknown): string | null {
  return typeof value === "string" && value.length <= THEME_PACKAGE_LIMITS.colorLength
    ? value
    : null;
}

function mergeColors(target: Record<string, string>, source: unknown): void {
  if (!isRecord(source)) return;
  let count = Object.keys(target).length;
  for (const [key, value] of Object.entries(source)) {
    const parsed = color(value);
    if (!parsed || key.length > 128 || key === "__proto__") continue;
    if (!Object.hasOwn(target, key)) {
      if (count >= THEME_PACKAGE_LIMITS.colors) continue;
      count += 1;
    }
    target[key] = parsed;
  }
}

/**
 * Keeps only the selectors the converter can match, so the window's conversion work stays
 * small however many rules a theme has. Lookup order and precedence are unchanged.
 */
function sanitizeRules(value: ReadonlyArray<unknown>): TokenColorRule[] {
  const rules: TokenColorRule[] = [];
  for (const rule of value.slice(0, THEME_PACKAGE_LIMITS.rulesPerFile)) {
    if (!isRecord(rule) || !isRecord(rule.settings)) continue;
    // Filter the whole scope before bounding it: the file cap already bounds the input, and every
    // kept selector is one of the converter's few, so de-duplication is the bound.
    const selectors = [...new Set(tokenRuleSelectors(rule.scope).filter(isConvertedSelector))];
    const foreground = color(rule.settings.foreground);
    const fontStyle = typeof rule.settings.fontStyle === "string" ? rule.settings.fontStyle : null;
    const settings = {
      ...(foreground ? { foreground } : {}),
      ...(fontStyle !== null && fontStyle.length <= 64 ? { fontStyle } : {}),
    };
    if (selectors.length === 0 || Object.keys(settings).length === 0) continue;
    rules.push({ scope: selectors, settings });
  }
  return rules;
}

/**
 * One rule per selector with the last foreground and font style any rule gave it. The converter
 * picks the longest matching selector and, among equal ones, the later rule, so this yields the
 * same colors while bounding the window's work by the converter's fixed selector set.
 */
function collapseRules(rules: ReadonlyArray<TokenColorRule>): TokenColorRule[] {
  const settings = new Map<string, { foreground?: string; fontStyle?: string }>();
  for (const rule of rules) {
    for (const selector of rule.scope) {
      const current = settings.get(selector) ?? {};
      settings.set(selector, {
        ...current,
        ...(rule.settings.foreground === undefined ? {} : { foreground: rule.settings.foreground }),
        ...(rule.settings.fontStyle === undefined ? {} : { fontStyle: rule.settings.fontStyle }),
      });
    }
  }
  return Array.from(settings, ([selector, value]) => ({ scope: [selector], settings: value }));
}

// VS Code's themeCompatibility.ts: an unscoped TextMate rule sets these workbench colors.
const TEXTMATE_GLOBAL_COLORS: Readonly<Record<string, ReadonlyArray<string>>> = {
  background: ["editor.background"],
  foreground: ["editor.foreground"],
  selection: ["editor.selectionBackground"],
  inactiveSelection: ["editor.inactiveSelectionBackground"],
  findMatchHighlight: ["editor.findMatchHighlightBackground"],
  currentFindMatchHighlight: ["editor.findMatchBackground"],
  lineHighlight: ["editor.lineHighlightBackground"],
  caret: ["editorCursor.foreground"],
};

/** VS Code's `convertSettings`: rules from a `.tmTheme` or a legacy `settings` array. */
function convertTextMateSettings(rules: ReadonlyArray<unknown>, result: ResolvedTheme): void {
  for (const rule of rules.slice(0, THEME_PACKAGE_LIMITS.rulesPerFile)) {
    if (!isRecord(rule) || rule.scope || !isRecord(rule.settings)) continue;
    for (const [key, colorIds] of Object.entries(TEXTMATE_GLOBAL_COLORS)) {
      const value = color(rule.settings[key]);
      if (value) for (const colorId of colorIds) result.colors[colorId] = value;
    }
  }
  result.tokenColors.push(...sanitizeRules(rules));
}

type PackageReader = Readonly<{
  read: (path: string) => Promise<string>;
}>;

async function loadTextMateRules(
  reader: PackageReader,
  path: string,
  cache: Map<string, ReadonlyArray<unknown>>,
  budget: ReadBudget,
): Promise<ReadonlyArray<unknown>> {
  const cached = cache.get(path);
  if (cached) return cached;
  budget.files += 1;
  if (budget.files > THEME_PACKAGE_LIMITS.themeFiles) fail("too-many-theme-files");
  const plist = parsePlist(await reader.read(path), path);
  if (!isRecord(plist) || !Array.isArray(plist.settings)) fail("theme-invalid", path);
  cache.set(path, plist.settings);
  return plist.settings;
}

/**
 * Resolves one theme file the way VS Code's `_loadColorTheme` does: the include
 * first, then this file's colors and rules over it. Shared includes are read once.
 */
async function loadTheme(
  reader: PackageReader,
  path: string,
  caches: { themes: Map<string, ResolvedTheme>; textMate: Map<string, ReadonlyArray<unknown>> },
  budget: ReadBudget,
  ancestors: ReadonlyArray<string>,
): Promise<ResolvedTheme> {
  if (ancestors.includes(path)) fail("include-cycle", path);
  if (ancestors.length >= THEME_PACKAGE_LIMITS.includeDepth) fail("include-too-deep", path);
  const cached = caches.themes.get(path);
  if (cached) {
    if (ancestors.length + cached.height > THEME_PACKAGE_LIMITS.includeDepth) {
      fail("include-too-deep", path);
    }
    return cached;
  }

  const result: ResolvedTheme = { colors: {}, tokenColors: [], height: 1 };
  if (!path.toLowerCase().endsWith(".json")) {
    convertTextMateSettings(await loadTextMateRules(reader, path, caches.textMate, budget), result);
    caches.themes.set(path, result);
    return result;
  }

  budget.files += 1;
  if (budget.files > THEME_PACKAGE_LIMITS.themeFiles) fail("too-many-theme-files");
  const value = parseJsoncObject(await reader.read(path), path);
  if (typeof value.include === "string") {
    const base = await loadTheme(
      reader,
      normalizePackagePath(value.include, path),
      caches,
      budget,
      [...ancestors, path],
    );
    Object.assign(result.colors, base.colors);
    result.tokenColors.push(...base.tokenColors);
    result.height = base.height + 1;
  }
  if (Array.isArray(value.settings)) {
    convertTextMateSettings(value.settings, result);
  } else {
    mergeColors(result.colors, value.colors);
    if (Array.isArray(value.tokenColors)) {
      result.tokenColors.push(...sanitizeRules(value.tokenColors));
    } else if (typeof value.tokenColors === "string") {
      const tokenPath = normalizePackagePath(value.tokenColors, path);
      convertTextMateSettings(
        await loadTextMateRules(reader, tokenPath, caches.textMate, budget),
        result,
      );
    }
  }
  caches.themes.set(path, result);
  return result;
}

function themeContributions(
  manifest: Record<string, unknown>,
): ReadonlyArray<Record<string, unknown>> {
  const contributes = isRecord(manifest.contributes) ? manifest.contributes : null;
  return Array.isArray(contributes?.themes) ? contributes.themes.filter(isRecord) : [];
}

/**
 * Reads the color themes of a VSIX whose checksum already matched. Nothing in
 * the package runs: only JSON, JSONC and plist text is read, and only the
 * files the manifest's color themes reach.
 */
export async function readThemePackage(
  bytes: Uint8Array<ArrayBuffer>,
  expected: ExpectedThemePackage,
  signal?: AbortSignal,
): Promise<ReadonlyArray<PackagedTheme>> {
  const entries = indexThemePackage(bytes);
  const budget: ReadBudget = { inflated: 0, files: 0 };
  const reader: PackageReader = {
    read: (path) => readEntryText(bytes, entries, path, budget, signal),
  };

  let manifest: Record<string, unknown>;
  try {
    manifest = parseJsoncObject(await reader.read("extension/package.json"), "package.json");
  } catch (cause) {
    if (isOpenVsxError(cause) && cause.code === "theme-invalid") fail("manifest-invalid");
    throw cause;
  }
  if (
    typeof manifest.publisher !== "string" ||
    manifest.publisher.toLowerCase() !== expected.namespace.toLowerCase() ||
    typeof manifest.name !== "string" ||
    manifest.name.toLowerCase() !== expected.name.toLowerCase() ||
    manifest.version !== expected.version
  ) {
    fail("manifest-mismatch");
  }
  if (
    typeof manifest.license !== "string" ||
    manifest.license.trim().toLowerCase() !== expected.license.trim().toLowerCase()
  ) {
    fail("license-mismatch");
  }
  const contributions = themeContributions(manifest);
  if (contributions.length === 0) fail("no-themes");
  if (contributions.length > THEME_PACKAGE_LIMITS.themes) fail("too-many-themes");

  // Labels such as `%themeLabel%` come from the package's default localization, as in VS Code.
  let localized: Record<string, unknown> | null = null;
  if (
    contributions.some((entry) => typeof entry.label === "string" && /^%.+%$/.test(entry.label)) &&
    entries.has("extension/package.nls.json")
  ) {
    try {
      localized = parseJsoncObject(
        await reader.read("extension/package.nls.json"),
        "package.nls.json",
      );
    } catch (cause) {
      if (!isOpenVsxError(cause) || cause.code !== "theme-invalid") throw cause;
    }
  }
  const labelOf = (value: unknown): string | null => {
    if (typeof value !== "string") return null;
    const key = /^%(.+)%$/.exec(value.trim())?.[1];
    const resolved = key === undefined ? value : localized?.[key];
    return typeof resolved === "string" && resolved.trim() ? resolved.trim().slice(0, 256) : null;
  };

  const caches = { themes: new Map<string, ResolvedTheme>(), textMate: new Map() };
  const themes: PackagedTheme[] = [];
  let rules = 0;
  for (const contribution of contributions) {
    signal?.throwIfAborted();
    if (typeof contribution.path !== "string") fail("theme-invalid", "path");
    const sourcePath = normalizePackagePath(contribution.path);
    const resolved = await loadTheme(reader, sourcePath, caches, budget, []);
    rules += resolved.tokenColors.length;
    if (rules > THEME_PACKAGE_LIMITS.rules) fail("too-many-token-rules");
    themes.push({
      label: labelOf(contribution.label),
      uiTheme: typeof contribution.uiTheme === "string" ? contribution.uiTheme : null,
      sourcePath,
      colors: resolved.colors,
      tokenColors: collapseRules(resolved.tokenColors),
    });
  }
  return themes;
}
