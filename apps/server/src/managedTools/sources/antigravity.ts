/**
 * Antigravity from Google's updater manifest and `.tar.gz` payload, ported from Noli's
 * `provider_cli_updates/antigravity.rs` with the fork's payload path rule. The manifest names
 * only its latest version, so a latest above the ceiling means no offer.
 */
import * as Effect from "effect/Effect";
import * as Schema from "effect/Schema";

import { digestFromHex } from "../managedToolFetch.ts";
import { makeOffer } from "../offer.ts";
import {
  escapeRegExp,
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
  "darwin-arm64": { manifest: "darwin_arm64", folder: "darwin-arm", file: "cli_mac_arm64.tar.gz" },
};

const decodeManifest = Schema.decodeEffect(
  Schema.fromJsonString(
    Schema.Struct({ version: Schema.String, url: Schema.String, sha512: Schema.String }),
  ),
);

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
    const manifest = yield* fetchJson(TOOL, context, {
      url: `${context.endpoints.antigravityManifests}/${PLATFORMS[host].manifest}.json`,
      redirects: "none",
      limit: MANIFEST_LIMIT,
      decode: decodeManifest,
    });
    const digest = /^[0-9a-f]{128}$/u.test(manifest.sha512)
      ? digestFromHex("sha512", manifest.sha512)
      : null;
    if (
      !/^\d+\.\d+\.\d+$/u.test(manifest.version) ||
      !officialPayload(
        context.endpoints.antigravityPayloads,
        manifest.version,
        manifest.url,
        host,
      ) ||
      digest === null
    ) {
      return yield* new ManagedToolSourceError({ tool: TOOL, reason: "identity" });
    }
    const version = manifest.version;
    if (!context.compatibility.offerable(TOOL, version)) return null;
    const offer = makeOffer(TOOL, version, [manifest.url, manifest.sha512]);
    return {
      offer,
      plan: {
        tool: TOOL,
        version,
        offerId: offer.id,
        source: "google",
        feed: context.feed,
        url: manifest.url,
        redirects: "none",
        digest,
        maxBytes: PAYLOAD_LIMIT,
        // The archive's one entry, `antigravity`, is its own top level.
        payload: { _tag: "Archive", format: "tar.gz", top: "antigravity" },
        executable: "antigravity",
        // The same forms the fork's existing `agy --version` parser accepts.
        versionOutput: new RegExp(`^(?:v|agy_acp_server_)?${escapeRegExp(version)}$`, "u"),
      },
    };
  }),
};
