import { sha256 } from "@noble/hashes/sha2";

import { fetchOpenVsxBytes, isOpenVsxError, OpenVsxError } from "./openVsxRegistry";
import {
  readThemePackage,
  THEME_PACKAGE_LIMITS,
  type ExpectedThemePackage,
  type PackagedTheme,
} from "./openVsxThemePackage";

export type ThemePackageRequest = Readonly<{
  packageUrl: string;
  checksumUrl: string;
  expected: ExpectedThemePackage;
}>;

export type ThemePackageResponse =
  | Readonly<{ ok: true; themes: ReadonlyArray<PackagedTheme> }>
  | Readonly<{ ok: false; code: OpenVsxError["code"] }>;

const CHECKSUM_BYTES = 256;

async function install(request: ThemePackageRequest): Promise<ReadonlyArray<PackagedTheme>> {
  // The window terminates this worker to cancel; the signal only satisfies the fetch API.
  const { signal } = new AbortController();
  const [{ bytes }, checksum] = await Promise.all([
    fetchOpenVsxBytes(request.packageUrl, THEME_PACKAGE_LIMITS.packageBytes, signal).catch(
      (cause: unknown) => {
        throw isOpenVsxError(cause) && cause.code === "response-too-large"
          ? new OpenVsxError({ code: "package-too-large" })
          : cause;
      },
    ),
    fetchOpenVsxBytes(request.checksumUrl, CHECKSUM_BYTES, signal),
  ]);
  const expected = new TextDecoder().decode(checksum.bytes).trim().split(/\s+/)[0] ?? "";
  if (!/^[a-f\d]{64}$/i.test(expected)) throw new OpenVsxError({ code: "checksum-invalid" });
  const actual = Array.from(sha256(bytes), (byte) => byte.toString(16).padStart(2, "0")).join("");
  if (actual !== expected.toLowerCase()) throw new OpenVsxError({ code: "checksum-mismatch" });
  return readThemePackage(bytes, request.expected);
}

self.addEventListener("message", (event: MessageEvent<ThemePackageRequest>) => {
  void install(event.data).then(
    (themes) =>
      self.postMessage({ ok: true, themes } satisfies ThemePackageResponse, { transfer: [] }),
    (cause: unknown) =>
      self.postMessage(
        {
          ok: false,
          code: isOpenVsxError(cause) ? cause.code : "archive-unreadable",
        } satisfies ThemePackageResponse,
        { transfer: [] },
      ),
  );
});
