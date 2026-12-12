/**
 * Antigravity from Google's updater manifest and `.tar.gz` payload, ported from Noli's
 * `provider_cli_updates/antigravity.rs` with the fork's payload path rule. The manifest names
 * only its latest version, so when that is above the ceiling the offer is the fork's pinned
 * ceiling build (`CEILING_PIN`), whose versioned payload Google's bucket keeps serving.
 */
import { compareSemverVersions } from "@noli/shared/semver";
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

/**
 * The ceiling's own build, offered while the manifest is ahead. It MUST move with Antigravity's
 * ceiling in `../tool-compatibility.json`; a pin for any other version is ignored. Paths are
 * under the payloads endpoint; the SHA-512s are the ones the spikes verified.
 */
export const CEILING_PIN: {
  readonly version: string;
  readonly payloads: Record<ManagedToolTarget, { readonly path: string; readonly sha512: string }>;
} = {
  version: "1.5.29",
  payloads: {
    "linux-x64": {
      path: "1.5.29-4984632496750592/linux-x64/cli_linux_x64.tar.gz",
      sha512:
        "c1a8daa2fba8a7e03d2281c524bf48ff8f76d83d8f91b8dda24d9638b913eed3c98a83bc7b2d3e46ca285ce908bc363ac0d04332a37b53ffa24bab989f892c26",
    },
    "darwin-arm64": {
      path: "1.5.29-4984632496750592/darwin-arm/cli_mac_arm64.tar.gz",
      sha512:
        "262f2eaadd97abf27d27a313240c83a05179ea1904c85ab9454d8c0da13ec4ff5dc40d7d1e0ce7ea158805c8c1c5c6ac57b57361199d11f4ece618b23da590b5",
    },
  },
};

let warnedStalePin = false;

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
    const manifest = yield* fetchJson(TOOL, context, {
      url: `${context.endpoints.antigravityManifests}/${PLATFORMS[host].manifest}.json`,
      redirects: "none",
      limit: MANIFEST_LIMIT,
      decode: decodeManifest,
    });
    const ceiling = context.compatibility.ceiling(TOOL);
    let build = manifest;
    if (
      /^\d+\.\d+\.\d+$/u.test(manifest.version) &&
      ceiling !== null &&
      compareSemverVersions(manifest.version, ceiling) > 0
    ) {
      if (CEILING_PIN.version !== ceiling) {
        if (!warnedStalePin) {
          warnedStalePin = true;
          yield* Effect.logWarning("Ignoring an Antigravity pin that is not the ceiling", {
            pin: CEILING_PIN.version,
            ceiling,
          });
        }
        return null;
      }
      const pinned = CEILING_PIN.payloads[host];
      build = {
        version: CEILING_PIN.version,
        url: `${context.endpoints.antigravityPayloads}${pinned.path}`,
        sha512: pinned.sha512,
      };
    }
    // A pinned build passes the same identity checks as the manifest's own.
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
        // The archive's one entry, `antigravity`, is its own top level.
        payload: { _tag: "Archive", format: "tar.gz", top: "antigravity" },
        executable: "antigravity",
        // The same forms the fork's existing `agy --version` parser accepts.
        versionOutput: new RegExp(`^(?:v|agy_acp_server_)?${escapeRegExp(version)}$`, "u"),
      },
    };
  }),
};
