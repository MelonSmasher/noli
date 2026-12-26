/**
 * Antigravity from Google's updater manifest and `.tar.gz` payload, ported from Noli's
 * `provider_cli_updates/antigravity.rs` with the fork's payload path rule. The manifest names
 * only its latest version, which is the offer unless it is withheld.
 */
import * as Effect from "effect/Effect";
import * as Schema from "effect/Schema";

import { digestFromHex } from "../managedToolFetch.ts";
import { makeOffer } from "../offer.ts";
import {
  escapeRegExp,
  executableName,
  fetchJson,
  type ManagedToolSource,
  ManagedToolSourceError,
  managedToolTarget,
  type ManagedToolTarget,
  PAYLOAD_LIMIT,
} from "./common.ts";

const TOOL = "antigravity";
const MANIFEST_LIMIT = 64 * 1024;

const PLATFORMS: Record<
  ManagedToolTarget,
  { readonly manifest: string; readonly folder: string; readonly file: string }
> = {
  "linux-x64": { manifest: "linux_amd64", folder: "linux-x64", file: "cli_linux_x64.tar.gz" },
  "linux-arm64": { manifest: "linux_arm64", folder: "linux-arm", file: "cli_linux_arm64.tar.gz" },
  "darwin-x64": { manifest: "darwin_amd64", folder: "darwin-x64", file: "cli_mac_x64.tar.gz" },
  "darwin-arm64": { manifest: "darwin_arm64", folder: "darwin-arm", file: "cli_mac_arm64.tar.gz" },
  "win32-x64": { manifest: "windows_amd64", folder: "windows-x64", file: "cli_windows_x64.exe" },
  "win32-arm64": {
    manifest: "windows_arm64",
    folder: "windows-arm",
    file: "cli_windows_arm64.exe",
  },
};

const decodeManifest = Schema.decodeEffect(
  Schema.fromJsonString(
    Schema.Struct({ version: Schema.String, url: Schema.String, sha512: Schema.String }),
  ),
);

const sha512Digest = (hex: string) =>
  /^[0-9a-f]{128}$/u.test(hex) ? digestFromHex("sha512", hex) : null;

/** `<payloads><version>-<build>/<folder>/<file>`, with nothing else in or after the path. */
function officialPayload(
  payloads: string,
  version: string,
  url: string,
  target: ManagedToolTarget,
) {
  const parsed = URL.parse(url);
  if (parsed === null || parsed.href !== url || parsed.search !== "" || parsed.hash !== "") {
    return false;
  }
  const prefix = `${payloads}${version}-`;
  const rest = url.startsWith(prefix) ? url.slice(prefix.length) : "";
  const { folder, file } = PLATFORMS[target];
  return new RegExp(`^\\d+/${escapeRegExp(folder)}/${escapeRegExp(file)}$`, "u").test(rest);
}

export const antigravitySource: ManagedToolSource = {
  tool: TOOL,
  label: "Antigravity",
  supports: (host) => managedToolTarget(host) !== null,
  check: Effect.fn("ManagedToolSource.antigravity")(function* (context) {
    const host = managedToolTarget(context.host);
    if (host === null) {
      return yield* new ManagedToolSourceError({ tool: TOOL, reason: "unsupported_platform" });
    }
    const build = yield* fetchJson(TOOL, context, {
      url: `${context.endpoints.antigravityManifests}/${PLATFORMS[host].manifest}.json`,
      redirects: "none",
      limit: MANIFEST_LIMIT,
      decode: decodeManifest,
    });
    const digest = sha512Digest(build.sha512);
    if (
      !/^\d+\.\d+\.\d+$/u.test(build.version) ||
      !officialPayload(context.endpoints.antigravityPayloads, build.version, build.url, host) ||
      digest === null
    ) {
      return yield* new ManagedToolSourceError({ tool: TOOL, reason: "identity" });
    }
    const version = build.version;
    if (!context.compatibility.offerable(TOOL, version)) return null;
    const offer = makeOffer(TOOL, version, [build.url, build.sha512]);
    return {
      offer,
      plan: {
        tool: TOOL,
        version,
        offerId: offer.id,
        source: "google",
        feed: context.feed,
        url: build.url,
        redirects: "none",
        digest,
        maxBytes: PAYLOAD_LIMIT,
        // The archive's one entry, `antigravity`, is its own top level. Windows gets the bare file.
        payload: PLATFORMS[host].file.endsWith(".exe")
          ? { _tag: "Executable" }
          : { _tag: "Archive", format: "tar.gz", top: "antigravity" },
        executable: executableName(host, "antigravity"),
        // The same forms the fork's existing `agy --version` parser accepts.
        versionOutput: new RegExp(`^(?:v|agy_acp_server_)?${escapeRegExp(version)}$`, "u"),
      },
    };
  }),
};
