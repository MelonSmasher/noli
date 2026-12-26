/**
 * Claude Code from its npm platform package, ported from Noli's `native_identity` and
 * `archive_identity`: the wrapper names the exact platform package version, the platform package
 * sits at its canonical registry tarball with SHA-512 integrity, and nothing follows a redirect.
 * The wrapper itself is never installed, so no lifecycle script exists to run.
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

const TOOL = "claude-code";
const WRAPPER = "@anthropic-ai/claude-code";
// The abbreviated packument lists every version; it is about 0.5 MB today.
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

const Dist = Schema.Struct({ tarball: Schema.String, integrity: Schema.String });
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
const decodeWrapperVersion = Schema.decodeUnknownEffect(
  Schema.Struct({
    version: Schema.String,
    optionalDependencies: Schema.optionalKey(Schema.Record(Schema.String, Schema.String)),
    dist: Dist,
  }),
);
const decodeNativeVersion = Schema.decodeEffect(
  Schema.fromJsonString(
    Schema.Struct({
      name: Schema.String,
      version: Schema.String,
      os: Schema.Array(Schema.String),
      cpu: Schema.Array(Schema.String),
      dist: Dist,
    }),
  ),
);

const tarballUrl = (registry: string, name: string, version: string) =>
  `${registry}/${name}/-/${name.split("/").at(-1)}-${version}.tgz`;

export const claudeCodeSource: ManagedToolSource = {
  tool: TOOL,
  label: "Claude Code",
  supports: (host) => managedToolTarget(host) !== null,
  check: Effect.fn("ManagedToolSource.claudeCode")(function* (context) {
    const host = managedToolTarget(context.host);
    if (host === null) {
      return yield* new ManagedToolSourceError({ tool: TOOL, reason: "unsupported_platform" });
    }
    const registry = context.endpoints.npm;
    const identity = () => new ManagedToolSourceError({ tool: TOOL, reason: "identity" });
    const packument = yield* fetchJson(TOOL, context, {
      url: `${registry}/${WRAPPER}`,
      redirects: "none",
      limit: PACKUMENT_LIMIT,
      accept: ABBREVIATED,
      decode: decodePackument,
    });
    if (packument.name !== WRAPPER) return yield* identity();
    const version = newestOfferable(
      context.compatibility,
      TOOL,
      Object.keys(packument.versions),
      packument["dist-tags"].latest,
    );
    if (version === null) return null;
    const wrapper = yield* decodeWrapperVersion(packument.versions[version]).pipe(
      Effect.mapError(
        (cause) => new ManagedToolSourceError({ tool: TOOL, reason: "metadata", cause }),
      ),
    );
    const native = `${WRAPPER}-${host}`;
    if (
      wrapper.version !== version ||
      wrapper.optionalDependencies?.[native] !== version ||
      wrapper.dist.tarball !== tarballUrl(registry, WRAPPER, version) ||
      digestFromNpmIntegrity(wrapper.dist.integrity) === null
    ) {
      return yield* identity();
    }

    const metadata = yield* fetchJson(TOOL, context, {
      url: `${registry}/${native}/${version}`,
      redirects: "none",
      decode: decodeNativeVersion,
    });
    const platform = PLATFORMS[host];
    const digest = digestFromNpmIntegrity(metadata.dist.integrity);
    const url = tarballUrl(registry, native, version);
    if (
      metadata.name !== native ||
      metadata.version !== version ||
      metadata.dist.tarball !== url ||
      !metadata.os.includes(platform.os) ||
      !metadata.cpu.includes(platform.cpu) ||
      digest === null
    ) {
      return yield* identity();
    }
    const offer = makeOffer(TOOL, version, [
      wrapper.dist.integrity,
      native,
      version,
      metadata.dist.integrity,
    ]);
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
        executable: executableName(host, "package/claude"),
        manifest: { path: "package/package.json", fields: { name: native, version } },
        versionOutput: `${version} (Claude Code)`,
      },
    };
  }),
};
