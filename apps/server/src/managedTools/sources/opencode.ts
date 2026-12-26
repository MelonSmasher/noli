/**
 * OpenCode 2.x from its npm platform package: the binary alone, at its canonical registry tarball
 * with SHA-512 integrity, and nothing follows a redirect. The `@opencode/cli` wrapper runs a
 * postinstall script, so it is never fetched or installed.
 */
import * as Effect from "effect/Effect";
import * as Schema from "effect/Schema";

import { digestFromNpmIntegrity } from "../managedToolFetch.ts";
import { makeOffer } from "../offer.ts";
import { newestOfferable } from "../toolCompatibility.ts";
import {
  executableName,
  fetchJson,
  type ManagedToolSource,
  ManagedToolSourceError,
  managedToolTarget,
  type ManagedToolTarget,
  PAYLOAD_LIMIT,
} from "./common.ts";

const TOOL = "opencode";
const SCOPE = "@opencode/cli";
const PACKUMENT_LIMIT = 16 * 1024 * 1024;
const ABBREVIATED = "application/vnd.npm.install-v1+json";

const PLATFORMS: Record<ManagedToolTarget, { readonly os: string; readonly cpu: string }> = {
  "linux-x64": { os: "linux", cpu: "x64" },
  "linux-arm64": { os: "linux", cpu: "arm64" },
  "darwin-x64": { os: "darwin", cpu: "x64" },
  "darwin-arm64": { os: "darwin", cpu: "arm64" },
  "win32-x64": { os: "win32", cpu: "x64" },
  "win32-arm64": { os: "win32", cpu: "arm64" },
};

// Entries are decoded only for the chosen version; an odd old one must not break the list.
const decodePackument = Schema.decodeEffect(
  Schema.fromJsonString(
    Schema.Struct({
      name: Schema.String,
      "dist-tags": Schema.Struct({ latest: Schema.String }),
      versions: Schema.Record(Schema.String, Schema.Unknown),
    }),
  ),
);
const decodePlatformVersion = Schema.decodeEffect(
  Schema.fromJsonString(
    Schema.Struct({
      name: Schema.String,
      version: Schema.String,
      os: Schema.Array(Schema.String),
      cpu: Schema.Array(Schema.String),
      dist: Schema.Struct({ tarball: Schema.String, integrity: Schema.String }),
    }),
  ),
);

const tarballUrl = (registry: string, name: string, version: string) =>
  `${registry}/${name}/-/${name.split("/").at(-1)}-${version}.tgz`;

export const opencodeSource: ManagedToolSource = {
  tool: TOOL,
  label: "OpenCode",
  supports: (host) => managedToolTarget(host) !== null,
  check: Effect.fn("ManagedToolSource.opencode")(function* (context) {
    const host = managedToolTarget(context.host);
    if (host === null) {
      return yield* new ManagedToolSourceError({ tool: TOOL, reason: "unsupported_platform" });
    }
    const registry = context.endpoints.npm;
    const identity = () => new ManagedToolSourceError({ tool: TOOL, reason: "identity" });
    const name = `${SCOPE}-${host.replace("win32", "windows")}`;
    const packument = yield* fetchJson(TOOL, context, {
      url: `${registry}/${name}`,
      redirects: "none",
      limit: PACKUMENT_LIMIT,
      accept: ABBREVIATED,
      decode: decodePackument,
    });
    if (packument.name !== name) return yield* identity();
    const version = newestOfferable(
      context.compatibility,
      TOOL,
      Object.keys(packument.versions),
      packument["dist-tags"].latest,
    );
    if (version === null) return null;

    const metadata = yield* fetchJson(TOOL, context, {
      url: `${registry}/${name}/${version}`,
      redirects: "none",
      decode: decodePlatformVersion,
    });
    const platform = PLATFORMS[host];
    const digest = digestFromNpmIntegrity(metadata.dist.integrity);
    const url = tarballUrl(registry, name, version);
    if (
      metadata.name !== name ||
      metadata.version !== version ||
      metadata.dist.tarball !== url ||
      !metadata.os.includes(platform.os) ||
      !metadata.cpu.includes(platform.cpu) ||
      digest === null
    ) {
      return yield* identity();
    }
    const offer = makeOffer(TOOL, version, [name, version, metadata.dist.integrity]);
    return {
      offer,
      plan: {
        tool: TOOL,
        version,
        offerId: offer.id,
        source: "npm",
        feed: context.feed,
        url,
        redirects: "none",
        digest,
        maxBytes: PAYLOAD_LIMIT,
        payload: { _tag: "Archive", format: "tar.gz", top: "package" },
        executable: executableName(host, "package/bin/opencode"),
        manifest: { path: "package/package.json", fields: { name, version } },
        versionOutput: `opencode v${version}`,
      },
    };
  }),
};
