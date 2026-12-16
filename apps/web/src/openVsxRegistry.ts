import * as Schema from "effect/Schema";

// No GT import: the package worker loads this, and its errors cross `postMessage` as a code.
// `openVsxThemes.ts` holds the translatable text for each code.

/** Open VSX's API answers here; every file it serves redirects to the content host. */
export const OPEN_VSX_REGISTRY_ORIGIN = "https://open-vsx.org";
export const OPEN_VSX_CONTENT_ORIGIN = "https://openvsx.eclipsecontent.org";

const OPEN_VSX_ERROR_CODES = [
  "destination",
  "unavailable",
  "timeout",
  "response-too-large",
  "response-unreadable",
  "package-too-large",
  "checksum-invalid",
  "checksum-mismatch",
  "archive-unreadable",
  "archive-unsafe",
  "archive-too-large",
  "manifest-missing",
  "manifest-invalid",
  "manifest-mismatch",
  "license-mismatch",
  "no-themes",
  "too-many-themes",
  "theme-invalid",
  "include-cycle",
  "include-too-deep",
  "too-many-theme-files",
  "too-many-token-rules",
] as const;

export type OpenVsxErrorCode = (typeof OPEN_VSX_ERROR_CODES)[number];

/** An Open VSX request or package that Noli refused; `detail` names the file, for the message. */
export class OpenVsxError extends Schema.TaggedError<OpenVsxError>()("OpenVsxError", {
  code: Schema.Literals(OPEN_VSX_ERROR_CODES),
  detail: Schema.optional(Schema.String),
}) {
  override get message(): string {
    return this.detail ? `${this.code}: ${this.detail}` : this.code;
  }
}

export const isOpenVsxError = Schema.is(OpenVsxError);

const PATH_SEGMENT = /^[A-Za-z0-9][A-Za-z0-9._-]{0,127}$/;

export type OpenVsxIdentity = Readonly<{ namespace: string; name: string; version: string }>;

export function isOpenVsxPathSegment(value: unknown): value is string {
  return typeof value === "string" && PATH_SEGMENT.test(value) && !value.includes("..");
}

/**
 * The content-host URL of a registry file (`/api/<ns>/<name>/<version>/file/<file>` redirects
 * to `<content>/<ns>/<name>/<version>/<file>`). Requesting it directly means no redirect is ever
 * followed. Another host, extension or a platform-specific build is refused.
 */
export function openVsxContentUrl(value: unknown, identity: OpenVsxIdentity): string | null {
  if (typeof value !== "string") return null;
  let url: URL;
  try {
    url = new URL(value);
  } catch {
    return null;
  }
  if (url.origin !== OPEN_VSX_REGISTRY_ORIGIN || url.search || url.hash) return null;
  const segments = url.pathname.split("/");
  // ["", "api", ns, name, version, "file", fileName]
  if (segments.length !== 7 || segments[1] !== "api" || segments[5] !== "file") return null;
  const [namespace, name, version, fileName] = [segments[2], segments[3], segments[4], segments[6]];
  if (
    namespace?.toLowerCase() !== identity.namespace.toLowerCase() ||
    name?.toLowerCase() !== identity.name.toLowerCase() ||
    version !== identity.version ||
    !isOpenVsxPathSegment(fileName)
  ) {
    return null;
  }
  return `${OPEN_VSX_CONTENT_ORIGIN}/${namespace}/${name}/${version}/${fileName}`;
}

function assertAllowedDestination(url: string): void {
  let origin: string;
  try {
    origin = new URL(url).origin;
  } catch {
    throw new OpenVsxError({ code: "destination" });
  }
  if (origin !== OPEN_VSX_REGISTRY_ORIGIN && origin !== OPEN_VSX_CONTENT_ORIGIN) {
    throw new OpenVsxError({ code: "destination" });
  }
}

/**
 * The only way Noli reaches Open VSX. The origin is checked before the request
 * leaves, and `redirect: "error"` makes the browser fail rather than follow a
 * redirect to a host that was never checked. No cookies, no referrer.
 */
export async function fetchOpenVsxBytes(
  url: string,
  limit: number,
  signal: AbortSignal,
): Promise<Readonly<{ bytes: Uint8Array<ArrayBuffer>; contentType: string }>> {
  assertAllowedDestination(url);
  let response: Response;
  try {
    response = await fetch(url, {
      cache: "default",
      credentials: "omit",
      mode: "cors",
      redirect: "error",
      referrerPolicy: "no-referrer",
      signal,
    });
  } catch (cause) {
    signal.throwIfAborted();
    throw new OpenVsxError({ code: "unavailable", detail: String(cause) });
  }
  if (!response.ok) {
    await response.body?.cancel().catch(() => undefined);
    throw new OpenVsxError({ code: "unavailable", detail: `HTTP ${response.status}` });
  }
  const contentType = response.headers.get("content-type") ?? "";
  const declared = Number(response.headers.get("content-length"));
  if (Number.isFinite(declared) && declared > limit) {
    await response.body?.cancel().catch(() => undefined);
    throw new OpenVsxError({ code: "response-too-large" });
  }
  if (!response.body) throw new OpenVsxError({ code: "response-unreadable" });

  const reader = response.body.getReader();
  const chunks: Uint8Array[] = [];
  let length = 0;
  try {
    while (true) {
      const { done, value } = await reader.read();
      if (done) break;
      length += value.byteLength;
      if (length > limit) {
        await reader.cancel().catch(() => undefined);
        throw new OpenVsxError({ code: "response-too-large" });
      }
      chunks.push(value);
    }
  } catch (cause) {
    signal.throwIfAborted();
    if (isOpenVsxError(cause)) throw cause;
    throw new OpenVsxError({ code: "unavailable", detail: String(cause) });
  } finally {
    reader.releaseLock();
  }
  const bytes = new Uint8Array(length);
  let offset = 0;
  for (const chunk of chunks) {
    bytes.set(chunk, offset);
    offset += chunk.byteLength;
  }
  return { bytes, contentType };
}

export async function fetchOpenVsxJson(
  url: string,
  limit: number,
  signal: AbortSignal,
): Promise<unknown> {
  const { bytes } = await fetchOpenVsxBytes(url, limit, signal);
  try {
    return JSON.parse(new TextDecoder().decode(bytes)) as unknown;
  } catch {
    throw new OpenVsxError({ code: "response-unreadable" });
  }
}
