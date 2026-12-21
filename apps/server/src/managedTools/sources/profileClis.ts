import type { ProfileCliTool } from "@noli/contracts";
import * as Effect from "effect/Effect";
import * as Schema from "effect/Schema";

import { digestFromHex, digestFromNpmIntegrity, formatDigest } from "../managedToolFetch.ts";
import { makeOffer } from "../offer.ts";
import type { ManagedToolInstallPlan } from "../ManagedToolStore.ts";
import {
  escapeRegExp,
  fetchJson,
  managedToolTarget,
  type ManagedToolSource,
  type ManagedToolSourceContext,
  ManagedToolSourceError,
  PAYLOAD_LIMIT,
  releaseChecksum,
} from "./common.ts";

type Artifact = Pick<
  ManagedToolInstallPlan,
  "source" | "url" | "digest" | "payload" | "versionOutput" | "manifest" | "bun"
>;
const identity = (tool: ProfileCliTool) => new ManagedToolSourceError({ tool, reason: "identity" });

const decodeCursor = Schema.decodeEffect(
  Schema.fromJsonString(
    Schema.Struct({
      version: Schema.String,
      platforms: Schema.Record(
        Schema.String,
        Schema.Struct({ url: Schema.String, sha256: Schema.String }),
      ),
    }),
  ),
);

const decodeNpm = Schema.decodeEffect(
  Schema.fromJsonString(
    Schema.Struct({
      name: Schema.String,
      version: Schema.String,
      dist: Schema.Struct({ tarball: Schema.String, integrity: Schema.String }),
    }),
  ),
);

const npmArchive = Effect.fn("ManagedToolSource.npmArchive")(function* (
  context: ManagedToolSourceContext,
  name: string,
  version: string,
) {
  const base = context.endpoints.npm + "/" + name;
  const metadata = yield* fetchJson("cafe", context, {
    url: base + "/" + version,
    redirects: "none",
    decode: decodeNpm,
  });
  const url = base + "/-/" + name.split("/")[1] + "-" + version + ".tgz";
  const digest = digestFromNpmIntegrity(metadata.dist.integrity);
  if (
    metadata.name !== name ||
    metadata.version !== version ||
    !digest ||
    metadata.dist.tarball !== url
  )
    return yield* identity("cafe");
  return { url, digest };
});

// Read only the qualified release's metadata. No installer or package lifecycle script runs.
const resolve = Effect.fn("ManagedToolSource.profileCli")(function* (
  tool: ProfileCliTool,
  context: ManagedToolSourceContext,
  version: string,
) {
  const target = managedToolTarget(context.host);
  if (!target) return yield* new ManagedToolSourceError({ tool, reason: "unsupported_platform" });
  const { cursor, gitea } = context.endpoints;
  if (tool === "origin") {
    // Cursor's stable channel still uses the original co/ prefix and a timestamped build id.
    const build = "2026.12.10-14-21-52-3332ebe";
    if (!build.startsWith(version + "-")) return yield* identity(tool);
    const base = cursor + "/" + build;
    const manifest = yield* fetchJson(tool, context, {
      url: base + "/manifest.json",
      redirects: "none",
      decode: decodeCursor,
    });
    const platform = manifest.platforms[target];
    const url = base + "/" + target + "/co.tar.gz";
    const digest = platform && digestFromHex("sha256", platform.sha256);
    if (manifest.version !== build || !digest || platform?.url !== url)
      return yield* identity(tool);
    return {
      source: "cursor",
      url,
      digest,
      payload: { _tag: "Archive", format: "tar.gz", top: null },
      versionOutput: build,
    } satisfies Artifact;
  }
  if (tool === "gt") {
    const base = gitea + "/" + version;
    const asset =
      "gitea-cli-" + version + "-" + (target === "linux-x64" ? "linux-amd64" : "darwin-arm64");
    const digest = yield* releaseChecksum(tool, context, base + "/checksums.txt", "none", asset);
    const v = escapeRegExp(version);
    return {
      source: "gitea",
      url: base + "/" + asset,
      digest,
      payload: { _tag: "Executable" },
      versionOutput: new RegExp(
        "^gt version " +
          v +
          " \\(\\d{4}-\\d{2}-\\d{2}\\)\\nhttps://gitea\\.com/gitea/cli/releases/tag/v" +
          v +
          "\\nbuilt with go[0-9.]+$",
        "u",
      ),
    } satisfies Artifact;
  }
  const name = "@gitcafe/cli";
  const runtime =
    target === "linux-x64" ? "@oven/bun-linux-x64-baseline" : "@oven/bun-darwin-aarch64";
  const [cli, bun] = yield* Effect.all(
    [npmArchive(context, name, version), npmArchive(context, runtime, "1.4.5")],
    { concurrency: 2 },
  );
  return {
    source: "npm",
    ...cli,
    bun,
    payload: { _tag: "Archive", format: "tar.gz", top: "package" },
    manifest: { path: "package/package.json", fields: { name, version } },
    versionOutput: "cafe " + version,
  } satisfies Artifact;
});

function source(tool: ProfileCliTool, label: string): ManagedToolSource {
  return {
    tool,
    label,
    supports: (host) => managedToolTarget(host) !== null,
    check: Effect.fn("ManagedToolSource.profileCheck")(function* (
      context: ManagedToolSourceContext,
    ) {
      const version = context.compatibility.pinnedVersion(tool);
      if (!version || !context.compatibility.offerable(tool, version)) return null;
      const artifact: Artifact = yield* resolve(tool, context, version);
      const offer = makeOffer(tool, version, [
        artifact.url,
        formatDigest(artifact.digest),
        ...(artifact.bun ? [artifact.bun.url, formatDigest(artifact.bun.digest)] : []),
      ]);
      return {
        offer,
        plan: {
          ...artifact,
          tool,
          version,
          offerId: offer.id,
          feed: context.feed,
          redirects: "none" as const,
          maxBytes: PAYLOAD_LIMIT,
          executable: tool === "cafe" ? "package/cafe" : tool,
        },
      };
    }),
  };
}

export const profileCliSources = [
  source("origin", "Cursor Origin"),
  source("cafe", "GitCafe CLI + Bun"),
  source("gt", "Gitea CLI"),
];
