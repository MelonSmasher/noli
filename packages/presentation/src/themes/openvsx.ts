import { unzipSync } from "fflate";
import { appearanceOf, parseJsonc, pickColors, type Theme, type ThemeVariant } from "./palette";
import { isRecord } from "./type-guard";

// Open VSX (the open VS Code extension registry) as a color-theme source,
// following T3 Code's openVsxThemes.ts: search the Themes category, keep
// extensions whose manifest contributes color themes under an open-source
// license, then download the .vsix, verify its SHA-256 and read the theme
// files out of it. Only the colors the palette and the terminal use are kept.
//
// Network, timers and hashing come from the host (`OpenVsxHost`), so the same
// code runs on the desktop webview and on React Native.

const API = "https://open-vsx.org/api";
const TIMEOUT_MS = 10_000;
const MAX_VSIX_BYTES = 20 * 1024 * 1024;
const MAX_JSON_BYTES = 512 * 1024;
const MAX_THEMES = 40;
const MAX_INCLUDE_DEPTH = 8;
const LICENSES: Record<string, true> = {
  "0BSD": true, "Apache-2.0": true, "BSD-2-Clause": true, "BSD-3-Clause": true, "CC0-1.0": true,
  ISC: true, MIT: true, "MPL-2.0": true, Unlicense: true,
};

export type ThemeSort = "relevance" | "downloadCount" | "rating" | "timestamp";
export type ThemeListing = {
  id: string;
  name: string;
  publisher: string;
  description: string;
  version: string;
  downloads: number;
  icon: string | null;
  vsix: string;
  sha256: string;
  /** Color-theme labels from the manifest, so results can be told apart before install. */
  variants: string[];
};
type Contribution = { label?: unknown; uiTheme?: unknown; path?: unknown };

/** A streamed response body, as `ReadableStream<Uint8Array>` provides. */
export interface OpenVsxBody {
  getReader(): {
    read(): Promise<{ done: true; value?: Uint8Array } | { done: false; value: Uint8Array }>;
    cancel(reason?: unknown): Promise<void>;
    releaseLock(): void;
  };
}

/** The part of a fetch `Response` the Open VSX client reads. */
export interface OpenVsxResponse {
  readonly ok: boolean;
  readonly headers: { get(name: string): string | null };
  /**
   * The body, read as a stream with a running size cap. `null` means the
   * response has no body, as in fetch. A host whose fetch cannot stream
   * (React Native) leaves it undefined: the body is then read whole with
   * `arrayBuffer()`, after the content-length pre-check, and size-checked
   * once read.
   */
  readonly body?: OpenVsxBody | null;
  arrayBuffer(): Promise<ArrayBuffer>;
}

/** What the Open VSX client needs from its host. Pass bound functions (wrap `fetch` and the timers). */
export interface OpenVsxHost {
  /** A GET with `fetch`'s contract: rejects on network failure and when `signal` aborts. */
  fetch(url: string, init: { signal: AbortSignal }): Promise<OpenVsxResponse>;
  /** SHA-256 digest of `bytes`, e.g. `crypto.subtle.digest("SHA-256", bytes)`. */
  sha256(bytes: Uint8Array): Promise<ArrayBuffer | Uint8Array>;
  setTimeout(run: () => void, ms: number): unknown;
  clearTimeout(handle: unknown): void;
}

/** Only open-vsx.org may hand us package URLs. */
function trusted(value: unknown): string | null {
  if (typeof value !== "string") return null;
  try {
    const url = new URL(value);
    return url.protocol === "https:" && url.hostname === "open-vsx.org" ? url.toString() : null;
  } catch {
    return null;
  }
}

async function fetchCapped(host: OpenVsxHost, url: string, limit: number, signal: AbortSignal | undefined, what: string): Promise<Uint8Array> {
  // The request and the body read share one deadline and the caller's signal.
  const controller = new AbortController();
  let timedOut = false;
  const timer = host.setTimeout(() => {
    timedOut = true;
    controller.abort(Object.assign(new Error("Open VSX took too long to respond."), { name: "TimeoutError" }));
  }, TIMEOUT_MS * (limit > MAX_JSON_BYTES ? 3 : 1));
  const forward = () => controller.abort(signal?.reason);
  if (signal?.aborted) forward();
  else signal?.addEventListener("abort", forward, { once: true });
  try {
    const response = await host.fetch(url, { signal: controller.signal }).catch((cause: unknown) => {
      if (signal?.aborted) throw cause;
      throw new Error(timedOut ? "Open VSX took too long to respond." : "Open VSX is unreachable.", { cause });
    });
    if (!response.ok) throw new Error(`Open VSX could not provide the ${what}.`);
    if (Number(response.headers.get("content-length")) > limit) throw new Error(`The ${what} is too large.`);
    if (response.body === null) throw new Error(`The ${what} is empty.`);
    if (response.body === undefined) {
      const bytes = new Uint8Array(await response.arrayBuffer());
      if (bytes.byteLength > limit) throw new Error(`The ${what} is too large.`);
      return bytes;
    }
    return await readCapped(response.body, limit, what);
  } finally {
    host.clearTimeout(timer);
    signal?.removeEventListener("abort", forward);
  }
}

async function readCapped(body: OpenVsxBody, limit: number, what: string): Promise<Uint8Array> {
  const reader = body.getReader();
  const chunks: Uint8Array[] = [];
  let length = 0;
  try {
    while (true) {
      const { done, value } = await reader.read();
      if (done) break;
      length += value.byteLength;
      if (length > limit) {
        await reader.cancel();
        throw new Error(`The ${what} is too large.`);
      }
      chunks.push(value);
    }
  } finally {
    reader.releaseLock();
  }
  const bytes = new Uint8Array(length);
  let offset = 0;
  for (const chunk of chunks) { bytes.set(chunk, offset); offset += chunk.byteLength; }
  return bytes;
}

async function fetchJson(host: OpenVsxHost, url: string, signal: AbortSignal | undefined, what: string): Promise<Record<string, unknown>> {
  return parseJsonc(new TextDecoder().decode(await fetchCapped(host, url, MAX_JSON_BYTES, signal, what)), `The ${what}`);
}

function contributions(manifest: Record<string, unknown>): Contribution[] {
  const themes = isRecord(manifest.contributes) ? manifest.contributes.themes : null;
  return Array.isArray(themes) ? themes.filter(isRecord) : [];
}

export async function searchThemes(host: OpenVsxHost, query: string, sort: ThemeSort, signal?: AbortSignal): Promise<ThemeListing[]> {
  const url = new URL(`${API}/-/search`);
  url.searchParams.set("query", query.trim());
  url.searchParams.set("category", "Themes");
  url.searchParams.set("sortBy", sort);
  url.searchParams.set("sortOrder", "desc");
  // Extras: icon themes and non-open licenses are filtered out below.
  url.searchParams.set("size", "16");
  const result = await fetchJson(host, url.toString(), signal, "search results");
  const extensions = Array.isArray(result.extensions) ? result.extensions.filter(isRecord) : [];
  const listings = await Promise.allSettled(extensions.map(async (entry): Promise<ThemeListing | null> => {
    const files = isRecord(entry.files) ? entry.files : {};
    const { namespace, name, version } = entry;
    const vsix = trusted(files.download);
    const sha256 = trusted(files.sha256);
    if (typeof namespace !== "string" || typeof name !== "string" || typeof version !== "string" || !vsix || !sha256) return null;
    const manifest = await fetchJson(host, `${API}/${encodeURIComponent(namespace)}/${encodeURIComponent(name)}/${encodeURIComponent(version)}/file/package.json`, signal, "extension manifest");
    const themes = contributions(manifest);
    if (!themes.length || typeof manifest.license !== "string" || !LICENSES[manifest.license.trim()]) return null;
    return {
      id: `${namespace}.${name}`,
      name: typeof entry.displayName === "string" && entry.displayName.trim() ? entry.displayName.trim() : name,
      publisher: namespace,
      description: typeof entry.description === "string" ? entry.description : "",
      version,
      downloads: typeof entry.downloadCount === "number" ? entry.downloadCount : 0,
      icon: trusted(files.icon),
      vsix,
      sha256,
      variants: themes.flatMap((t) => (typeof t.label === "string" ? [t.label] : [])),
    };
  }));
  signal?.throwIfAborted();
  if (extensions.length && listings.every((l) => l.status === "rejected")) throw new Error("Open VSX theme details are unavailable right now.");
  return listings.flatMap((l) => (l.status === "fulfilled" && l.value ? [l.value] : [])).slice(0, 10);
}

/** Resolves `./themes/x.json` against the file that names it, refusing to leave `extension/`. */
function packagePath(path: string, from = "extension/package.json"): string {
  if (path.length > 1024 || path.includes("\0") || /^[\\/]|^[a-z]:/i.test(path)) throw new Error("A theme path is not a safe relative path.");
  const segments = from.split("/").slice(0, -1);
  for (const segment of path.replaceAll("\\", "/").split("/")) {
    if (!segment || segment === ".") continue;
    if (segment === "..") {
      if (segments.length <= 1) throw new Error("A theme path escapes the extension package.");
      segments.pop();
    } else segments.push(segment);
  }
  return segments.join("/");
}

/** Reads a theme file's colors, following VS Code's `include` chain. */
function themeColors(files: Record<string, Uint8Array>, path: string, depth = 0): Record<string, string> {
  if (depth > MAX_INCLUDE_DEPTH) throw new Error("Theme includes are nested too deeply.");
  const bytes = files[path];
  if (!bytes) throw new Error(`${path} is missing from the package.`);
  const theme = parseJsonc(new TextDecoder().decode(bytes), path);
  const base = typeof theme.include === "string" ? themeColors(files, packagePath(theme.include, path), depth + 1) : {};
  return { ...base, ...pickColors(theme.colors) };
}

/** Builds variants from a manifest's contributions and the package's files. */
export function readVariants(manifest: Record<string, unknown>, files: Record<string, Uint8Array>, fallbackName: string): ThemeVariant[] {
  const variants: ThemeVariant[] = [];
  const entries = contributions(manifest);
  if (entries.length > MAX_THEMES) throw new Error("That extension contains too many theme variants.");
  for (const contribution of entries) {
    if (typeof contribution.path !== "string") throw new Error("A theme contribution has no path.");
    const colors = themeColors(files, packagePath(contribution.path));
    if (!colors["editor.background"] && !colors["editorPane.background"]) throw new Error("A theme has no editor background to build a palette from.");
    let label = typeof contribution.label === "string" && contribution.label.trim() ? contribution.label.trim() : fallbackName;
    // Labels are persisted as variant identities; disambiguate repeated contribution labels.
    if (variants.some((v) => v.label === label)) label = `${label} (${contribution.path})`;
    variants.push({ label, appearance: appearanceOf(colors, contribution.uiTheme), colors });
  }
  return variants;
}

export async function installTheme(host: OpenVsxHost, listing: ThemeListing, signal?: AbortSignal): Promise<Theme> {
  const [bytes, checksum] = await Promise.all([
    fetchCapped(host, listing.vsix, MAX_VSIX_BYTES, signal, "theme package"),
    fetchCapped(host, listing.sha256, 256, signal, "package checksum"),
  ]);
  const expected = new TextDecoder().decode(checksum).trim().split(/\s+/)[0]?.toLowerCase() ?? "";
  const actual = [...new Uint8Array(await host.sha256(bytes))].map((b) => b.toString(16).padStart(2, "0")).join("");
  if (!/^[\da-f]{64}$/.test(expected) || actual !== expected) throw new Error("That theme package failed its integrity check.");

  // Unpack only the manifest and JSON files: themes never need anything else.
  let files: Record<string, Uint8Array>;
  try {
    let total = 0;
    files = unzipSync(bytes, {
      filter: (file) => {
        if (file.name !== "extension/package.json" && !/^extension\/.+\.jsonc?$/i.test(file.name)) return false;
        total += file.originalSize;
        if (file.originalSize > MAX_JSON_BYTES * 4 || total > 64 * 1024 * 1024) throw new Error("too large");
        return true;
      },
    });
  } catch (cause) {
    throw new Error("That theme package could not be opened.", { cause });
  }
  const packaged = files["extension/package.json"];
  if (!packaged) throw new Error("That theme package has no manifest.");
  const manifest = parseJsonc(new TextDecoder().decode(packaged), "The extension manifest");
  if (`${manifest.publisher}.${manifest.name}`.toLowerCase() !== listing.id.toLowerCase() || manifest.version !== listing.version) {
    throw new Error("That package does not match the selected theme.");
  }
  if (typeof manifest.license !== "string" || !LICENSES[manifest.license.trim()]) throw new Error("That package does not have a supported open-source license.");
  const variants = readVariants(manifest, files, listing.name);
  if (!variants.length) throw new Error("That extension has no compatible color themes.");
  return { id: listing.id, name: listing.name, publisher: listing.publisher, version: listing.version, variants };
}
