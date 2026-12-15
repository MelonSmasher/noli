import { sha256 } from "@noble/hashes/sha2";
import { msg } from "gt-react";

import { m } from "./i18n/messages";
import {
  fetchOpenVsxBytes,
  fetchOpenVsxJson,
  isOpenVsxError,
  isOpenVsxPathSegment,
  OPEN_VSX_REGISTRY_ORIGIN,
  OpenVsxError,
  openVsxContentUrl,
  type OpenVsxErrorCode,
  type OpenVsxIdentity,
} from "./openVsxRegistry";
import type { PackagedTheme } from "./openVsxThemePackage";
import type { ThemePackageRequest, ThemePackageResponse } from "./openVsxThemePackage.worker";
import { getCustomThemes, type ThemeDefinition } from "./themePalette";
import {
  isVsCodeThemeFile,
  numberedThemeName,
  pairVsCodeThemes,
  parseVsCodeThemeFile,
  resolveThemeLabelCollisions,
  truncateThemeName,
} from "./vscodeThemeImport";

/** The licenses upstream accepted for redistributed themes; others are named, not hidden. */
export const OPEN_VSX_SUPPORTED_LICENSES: ReadonlySet<string> = new Set([
  "0BSD",
  "Apache-2.0",
  "BSD-2-Clause",
  "BSD-3-Clause",
  "CC0-1.0",
  "ISC",
  "MIT",
  "MPL-2.0",
  "Unlicense",
]);

const SEARCH_RESULTS = 8;
const SEARCH_BYTES = 512 * 1024;
const DETAIL_BYTES = 256 * 1024;
const ICON_BYTES = 256 * 1024;
const ICON_CONCURRENCY = 3;
const REQUEST_TIMEOUT_MS = 10_000;
const INSTALL_TIMEOUT_MS = 90_000;

export type OpenVsxThemeSort = "downloadCount" | "rating" | "timestamp" | "relevance";

export type OpenVsxThemeExtension = Readonly<{
  /** `namespace.name`, as Open VSX and VS Code write it. */
  id: string;
  namespace: string;
  extensionName: string;
  displayName: string;
  description: string;
  downloadCount: number;
  version: string;
  collectionId: string;
  iconUrl: string | null;
  pageUrl: string;
  packageUrl: string;
  checksumUrl: string;
}>;

export type OpenVsxThemeDetails = Readonly<{
  license: string;
  supported: boolean;
  sourceUrl: string | null;
}>;

function isRecord(value: unknown): value is Record<string, unknown> {
  return typeof value === "object" && value !== null && !Array.isArray(value);
}

function shortHash(value: string): string {
  return Array.from(sha256(new TextEncoder().encode(value)).slice(0, 6), (byte) =>
    byte.toString(16).padStart(2, "0"),
  ).join("");
}

// Ids match what upstream's installer wrote, so replacing one of its installs keeps theme ids.
function openVsxThemeId(extensionId: string, source: string): string {
  return `ovx-theme-${shortHash(`${extensionId}:${source}`)}`;
}

export function openVsxCollectionId(extensionId: string): string {
  const normalized = `open-vsx:${extensionId.toLowerCase()}`;
  return /^[a-z0-9][a-z0-9.:-]{0,127}$/.test(normalized)
    ? normalized
    : `open-vsx:${shortHash(extensionId)}`;
}

/**
 * The Open VSX release installed for this extension, read from the provenance
 * only an install writes. A user file that reuses the collection id has none.
 */
export function installedOpenVsxVersion(
  extension: Pick<OpenVsxThemeExtension, "id" | "collectionId">,
  themes: ReadonlyArray<ThemeDefinition> = getCustomThemes(),
): string | null {
  for (const theme of themes) {
    const source = theme.collection?.source;
    if (
      theme.collection?.id === extension.collectionId &&
      source?.registry === "open-vsx" &&
      source.extension.toLowerCase() === extension.id.toLowerCase()
    ) {
      return source.version;
    }
  }
  return null;
}

function text(value: unknown): string {
  return typeof value === "string" ? value.trim() : "";
}

function publicSourceUrl(value: unknown): string | null {
  const raw = typeof value === "string" ? value : isRecord(value) ? value.url : null;
  if (typeof raw !== "string") return null;
  try {
    const url = new URL(raw);
    return url.protocol === "https:" && !url.username && !url.password ? url.toString() : null;
  } catch {
    return null;
  }
}

function extensionFromSearchResult(value: unknown): OpenVsxThemeExtension | null {
  if (!isRecord(value) || !isRecord(value.files)) return null;
  const { namespace, name, version } = value;
  if (
    !isOpenVsxPathSegment(namespace) ||
    !isOpenVsxPathSegment(name) ||
    !isOpenVsxPathSegment(version)
  ) {
    return null;
  }
  const identity: OpenVsxIdentity = { namespace, name, version };
  const packageUrl = openVsxContentUrl(value.files.download, identity);
  const checksumUrl = openVsxContentUrl(value.files.sha256, identity);
  if (!packageUrl || !checksumUrl) return null;
  const id = `${namespace}.${name}`;
  return {
    id,
    namespace,
    extensionName: name,
    displayName: text(value.displayName).slice(0, 128) || name,
    description: text(value.description).slice(0, 512),
    downloadCount:
      typeof value.downloadCount === "number" && Number.isFinite(value.downloadCount)
        ? Math.max(0, value.downloadCount)
        : 0,
    version,
    collectionId: openVsxCollectionId(id),
    iconUrl: openVsxContentUrl(value.files.icon, identity),
    pageUrl: `${OPEN_VSX_REGISTRY_ORIGIN}/extension/${namespace}/${name}`,
    packageUrl,
    checksumUrl,
  };
}

/** The raster type the bytes actually are, whatever the server declared. */
function rasterImageType(bytes: Uint8Array): string | null {
  const startsWith = (...signature: number[]) =>
    signature.every((byte, index) => bytes[index] === byte);
  if (startsWith(0x89, 0x50, 0x4e, 0x47, 0x0d, 0x0a, 0x1a, 0x0a)) return "image/png";
  if (startsWith(0xff, 0xd8, 0xff)) return "image/jpeg";
  if (startsWith(0x47, 0x49, 0x46, 0x38)) return "image/gif";
  if (startsWith(0x52, 0x49, 0x46, 0x46) && String.fromCharCode(...bytes.slice(8, 12)) === "WEBP") {
    return "image/webp";
  }
  return null;
}

function deadline(signal: AbortSignal, timeoutMs: number) {
  const controller = new AbortController();
  const abort = () => controller.abort(signal.reason);
  signal.addEventListener("abort", abort, { once: true });
  if (signal.aborted) abort();
  const timer = setTimeout(
    () => controller.abort(new OpenVsxError({ code: "timeout" })),
    timeoutMs,
  );
  return {
    signal: controller.signal,
    /** A request cut off by the deadline reports a timeout; a cancelled one stays an abort. */
    settle(cause: unknown): never {
      if (!signal.aborted && controller.signal.aborted) throw new OpenVsxError({ code: "timeout" });
      throw cause;
    },
    dispose() {
      clearTimeout(timer);
      signal.removeEventListener("abort", abort);
    },
  };
}

/** One request: up to eight results, with nothing else fetched until the user acts on one. */
export async function searchOpenVsxThemes(
  query: string,
  { signal, sortBy = "downloadCount" }: { signal: AbortSignal; sortBy?: OpenVsxThemeSort },
): Promise<ReadonlyArray<OpenVsxThemeExtension>> {
  const searchText = query.trim().slice(0, 128);
  if (!searchText) return [];
  const url = new URL("/api/-/search", OPEN_VSX_REGISTRY_ORIGIN);
  url.searchParams.set("query", searchText);
  url.searchParams.set("category", "Themes");
  url.searchParams.set("sortBy", sortBy);
  url.searchParams.set("sortOrder", "desc");
  url.searchParams.set("size", String(SEARCH_RESULTS));
  const request = deadline(signal, REQUEST_TIMEOUT_MS);
  const value = await fetchOpenVsxJson(url.toString(), SEARCH_BYTES, request.signal)
    .catch(request.settle)
    .finally(request.dispose);
  if (!isRecord(value) || !Array.isArray(value.extensions)) {
    throw new OpenVsxError({ code: "response-unreadable" });
  }
  const results = new Map<string, OpenVsxThemeExtension>();
  for (const candidate of value.extensions) {
    if (results.size >= SEARCH_RESULTS) break;
    const extension = extensionFromSearchResult(candidate);
    if (extension && !results.has(extension.collectionId)) {
      results.set(extension.collectionId, extension);
    }
  }
  return [...results.values()];
}

async function fetchOpenVsxThemeDetails(
  extension: OpenVsxThemeExtension,
  signal: AbortSignal,
): Promise<OpenVsxThemeDetails> {
  const url = `${OPEN_VSX_REGISTRY_ORIGIN}/api/${extension.namespace}/${extension.extensionName}/${extension.version}`;
  const request = deadline(signal, REQUEST_TIMEOUT_MS);
  const value = await fetchOpenVsxJson(url, DETAIL_BYTES, request.signal)
    .catch(request.settle)
    .finally(request.dispose);
  if (
    !isRecord(value) ||
    text(value.namespace).toLowerCase() !== extension.namespace.toLowerCase() ||
    text(value.name).toLowerCase() !== extension.extensionName.toLowerCase() ||
    value.version !== extension.version
  ) {
    throw new OpenVsxError({ code: "response-unreadable" });
  }
  const license = text(value.license).slice(0, 64);
  return {
    license,
    supported: OPEN_VSX_SUPPORTED_LICENSES.has(license),
    sourceUrl: publicSourceUrl(value.repository) ?? publicSourceUrl(value.homepage),
  };
}

function runPackageWorker(
  request: ThemePackageRequest,
  signal: AbortSignal,
): Promise<ReadonlyArray<PackagedTheme>> {
  signal.throwIfAborted();
  const worker = new Worker(new URL("./openVsxThemePackage.worker.ts", import.meta.url), {
    type: "module",
  });
  const install = deadline(signal, INSTALL_TIMEOUT_MS);
  return new Promise<ReadonlyArray<PackagedTheme>>((resolve, reject) => {
    // Terminating the worker stops its download and parsing at once.
    const stop = () => {
      worker.terminate();
      try {
        install.settle(signal.reason);
      } catch (cause) {
        reject(cause);
      }
    };
    install.signal.addEventListener("abort", stop, { once: true });
    const fail = (code: "unavailable" | "archive-unreadable") => () => {
      worker.terminate();
      reject(new OpenVsxError({ code, detail: "worker" }));
    };
    // A worker that never loads is Noli's failure; an unreadable reply is the package's.
    worker.addEventListener("error", fail("unavailable"));
    worker.addEventListener("messageerror", fail("archive-unreadable"));
    worker.addEventListener("message", (event: MessageEvent<ThemePackageResponse>) => {
      worker.terminate();
      if (event.data.ok) resolve(event.data.themes);
      else reject(new OpenVsxError({ code: event.data.code }));
    });
    worker.postMessage(request, { transfer: [] });
  }).finally(() => {
    install.dispose();
    worker.terminate();
  });
}

function themeType(uiTheme: string | null): string | null {
  if (uiTheme === "vs") return "light";
  if (uiTheme === "vs-dark") return "dark";
  // VS Code's high-contrast kinds; the converter files them under light and dark.
  if (uiTheme === "hc-black" || uiTheme === "hc-light") return uiTheme;
  return null;
}

/** Converts a worker's packaged themes into the collection that replaces the installed one. */
export function openVsxThemeCollection(
  extension: OpenVsxThemeExtension,
  packaged: ReadonlyArray<PackagedTheme>,
): ReadonlyArray<ThemeDefinition> {
  const parsed = packaged.map((entry) => {
    const theme = {
      colors: entry.colors,
      tokenColors: entry.tokenColors,
      displayName: entry.label ?? extension.displayName,
      ...(themeType(entry.uiTheme) ? { type: themeType(entry.uiTheme) } : {}),
    };
    if (!isVsCodeThemeFile(theme)) throw new OpenVsxError({ code: "theme-invalid" });
    try {
      return {
        theme: parseVsCodeThemeFile(theme),
        sourceName: entry.sourcePath.split("/").at(-1) ?? entry.sourcePath,
        sourcePath: entry.sourcePath,
      };
    } catch {
      throw new OpenVsxError({ code: "theme-invalid", detail: entry.sourcePath });
    }
  });
  if (parsed.length === 0) throw new OpenVsxError({ code: "no-themes" });

  // Two contributions of one file keep distinct ids in contribution order.
  const extensionId = extension.id.toLowerCase();
  const occurrences = new Map<string, number>();
  const counts = new Map<string, number>();
  for (const { sourcePath } of parsed) counts.set(sourcePath, (counts.get(sourcePath) ?? 0) + 1);
  const resolved = resolveThemeLabelCollisions(parsed).map((theme, index) => {
    const { sourcePath } = parsed[index]!;
    const occurrence = occurrences.get(sourcePath) ?? 0;
    occurrences.set(sourcePath, occurrence + 1);
    const identity =
      counts.get(sourcePath) === 1 || occurrence === 0
        ? sourcePath
        : `${sourcePath}\0${occurrence}`;
    return { ...theme, id: openVsxThemeId(extensionId, identity) };
  });
  const paired = pairVsCodeThemes(resolved, {
    pairedId: (light, dark) => openVsxThemeId(extensionId, [light.id, dark.id].sort().join(":")),
  });
  const collection = {
    id: extension.collectionId,
    label: truncateThemeName(extension.displayName).trim() || extension.collectionId.slice(0, 48),
    source: { registry: "open-vsx" as const, extension: extension.id, version: extension.version },
  };
  // Pairing can leave two variants with one label ("Acme" and the paired "Acme Light/Dark").
  // Number the later one's label only; its id stays the stable hash.
  const labels = new Set<string>();
  return paired.map((theme) => {
    let label = theme.label;
    for (let suffix = 2; labels.has(label.toLowerCase()) && suffix < 100; suffix += 1) {
      label = numberedThemeName(theme.label, ` ${suffix}`);
    }
    labels.add(label.toLowerCase());
    return { ...theme, label, collection };
  });
}

/**
 * One dialog's Open VSX traffic. Details and icons are cached for the session
 * and fetched only for what the user looks at or picks; closing the dialog
 * (aborting `signal`) cancels everything and frees the icons.
 */
export function createOpenVsxSession(signal: AbortSignal) {
  const details = new Map<string, Promise<OpenVsxThemeDetails>>();
  const icons = new Map<string, Promise<string | null>>();
  const objectUrls: string[] = [];
  const iconQueue: Array<() => void> = [];
  let iconsInFlight = 0;

  signal.addEventListener(
    "abort",
    () => {
      iconQueue.length = 0;
      for (const url of objectUrls) URL.revokeObjectURL(url);
    },
    { once: true },
  );

  const nextIcon = () => {
    while (iconsInFlight < ICON_CONCURRENCY && iconQueue.length > 0) iconQueue.shift()!();
  };

  const loadIcon = async (url: string, cardSignal: AbortSignal): Promise<string | null> => {
    const request = deadline(AbortSignal.any([signal, cardSignal]), REQUEST_TIMEOUT_MS);
    const { bytes } = await fetchOpenVsxBytes(url, ICON_BYTES, request.signal).finally(
      request.dispose,
    );
    // No SVG: a blob URL takes this page's origin, and an SVG opened from it would run script.
    const type = rasterImageType(bytes);
    // The deadline's forwarding is gone once disposed, so read the sources themselves.
    if (!type || signal.aborted || cardSignal.aborted) return null;
    const objectUrl = URL.createObjectURL(new Blob([bytes], { type }));
    objectUrls.push(objectUrl);
    return objectUrl;
  };

  return {
    search: (query: string, options: { signal: AbortSignal; sortBy?: OpenVsxThemeSort }) =>
      searchOpenVsxThemes(query, options),

    details(extension: OpenVsxThemeExtension): Promise<OpenVsxThemeDetails> {
      const key = `${extension.collectionId}@${extension.version}`;
      let pending = details.get(key);
      if (!pending) {
        pending = fetchOpenVsxThemeDetails(extension, signal);
        // A failure is retried on the next click rather than cached.
        pending.catch(() => details.delete(key));
        details.set(key, pending);
      }
      return pending;
    },

    /**
     * Resolves to a blob URL. A card that leaves (`cardSignal`) drops its icon from the queue
     * or cancels its download; one card asks for each icon, since cards are keyed by it.
     */
    icon(url: string, cardSignal: AbortSignal): Promise<string | null> {
      const cached = icons.get(url);
      if (cached) return cached;
      let loaded = false;
      const pending = new Promise<string | null>((resolve) => {
        iconQueue.push(() => {
          if (cardSignal.aborted || signal.aborted) {
            resolve(null);
            return;
          }
          iconsInFlight += 1;
          void loadIcon(url, cardSignal)
            .catch(() => null)
            .then((objectUrl) => {
              loaded = objectUrl !== null;
              iconsInFlight -= 1;
              resolve(objectUrl);
              nextIcon();
            });
        });
      });
      icons.set(url, pending);
      // An icon cancelled before it loaded is fetched again if its card comes back.
      cardSignal.addEventListener(
        "abort",
        () => {
          if (!loaded) icons.delete(url);
        },
        { once: true },
      );
      nextIcon();
      return pending;
    },

    install(
      extension: OpenVsxThemeExtension,
      license: string,
      installSignal: AbortSignal,
    ): Promise<ReadonlyArray<ThemeDefinition>> {
      return runPackageWorker(
        {
          packageUrl: extension.packageUrl,
          checksumUrl: extension.checksumUrl,
          expected: {
            namespace: extension.namespace,
            name: extension.extensionName,
            version: extension.version,
            license,
          },
        },
        installSignal,
      ).then((packaged) => openVsxThemeCollection(extension, packaged));
    },
  };
}

export type OpenVsxSession = ReturnType<typeof createOpenVsxSession>;

const ERROR_MESSAGES: Readonly<Record<OpenVsxErrorCode, () => string>> = {
  destination: () => m(msg("Open VSX pointed to a server Noli does not contact.")),
  unavailable: () => m(msg("Open VSX is unavailable right now. Try again in a moment.")),
  timeout: () => m(msg("Open VSX took too long to respond.")),
  "response-too-large": () => m(msg("Open VSX returned an unexpectedly large response.")),
  "response-unreadable": () => m(msg("Open VSX returned an unreadable response.")),
  "package-too-large": () => m(msg("That theme extension is too large to import safely.")),
  "checksum-invalid": () => m(msg("That Open VSX theme has an invalid checksum.")),
  "checksum-mismatch": () => m(msg("That Open VSX theme failed its integrity check.")),
  "archive-unreadable": () => m(msg("That Open VSX extension package could not be opened.")),
  "archive-unsafe": () =>
    m(msg("That extension package has unsafe paths or entries, so it was not opened.")),
  "archive-too-large": () => m(msg("That extension package expands beyond the safe import limit.")),
  "manifest-missing": () => m(msg("That Open VSX extension has no readable manifest.")),
  "manifest-invalid": () => m(msg("That Open VSX extension has no readable manifest.")),
  "manifest-mismatch": () =>
    m(msg("That extension package does not match the selected Open VSX theme.")),
  "license-mismatch": () => m(msg("That extension package does not match its advertised license.")),
  "no-themes": () =>
    m(msg("That extension has no color themes. It may be an icon theme or another kind of theme.")),
  "too-many-themes": () =>
    m(msg("That extension contains too many color themes to import safely.")),
  "theme-invalid": () =>
    m(msg("One or more color themes in that extension could not be imported safely.")),
  "include-cycle": () => m(msg("Theme includes contain a cycle.")),
  "include-too-deep": () => m(msg("Theme includes are nested too deeply.")),
  "too-many-theme-files": () => m(msg("That extension references too many theme files.")),
  "too-many-token-rules": () =>
    m(msg("That extension has too many syntax color rules to import safely.")),
};

/** Text for an Open VSX failure; null for anything else, which callers word themselves. */
export function openVsxErrorMessage(cause: unknown): string | null {
  return isOpenVsxError(cause) ? ERROR_MESSAGES[cause.code]() : null;
}
