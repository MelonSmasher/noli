/**
 * What every managed-tool source shares: the host it resolves for, the publisher endpoints (a
 * test points them all at one loopback origin), the compatibility rules, and the result S3 offers.
 */
import type { UpdateFeed } from "@noli/shared/updateFeed";
import * as Effect from "effect/Effect";
import * as Schema from "effect/Schema";
import { parseChecksums } from "@noli/shared/releaseArchive";

import type { ManagedToolOffer } from "../offer.ts";
import {
  digestFromHex,
  fetchManagedToolMetadata,
  type ManagedToolFetchError,
  type ManagedToolRedirects,
} from "../managedToolFetch.ts";
import type { ManagedToolInstallPlan } from "../ManagedToolStore.ts";
import type { ManagedToolCompatibility, ManagedToolKey } from "../toolCompatibility.ts";

/** The systems a release ships for. Every other host reports the tool unsupported. */
const MANAGED_TOOL_TARGETS = [
  "linux-x64",
  "linux-arm64",
  "darwin-x64",
  "darwin-arm64",
  "win32-x64",
  "win32-arm64",
] as const;
export type ManagedToolTarget = (typeof MANAGED_TOOL_TARGETS)[number];

export const managedToolTarget = (host: ManagedToolHost): ManagedToolTarget | null =>
  MANAGED_TOOL_TARGETS.find((target) => target === `${host.platform}-${host.arch}`) ?? null;

/** `name` as the publisher's package holds it for `target`. */
export const executableName = (target: ManagedToolTarget, name: string) =>
  target.startsWith("win32-") ? `${name}.exe` : name;

export interface ManagedToolHost {
  readonly platform: NodeJS.Platform;
  readonly arch: string;
}

export interface ManagedToolEndpoints {
  readonly npm: string;
  readonly cursor: string;
  readonly gitea: string;
  readonly githubApi: string;
  readonly githubWeb: string;
  readonly gitlab: string;
  readonly antigravityManifests: string;
  /** Every Antigravity payload URL starts with this. */
  readonly antigravityPayloads: string;
}

export const DEFAULT_ENDPOINTS: ManagedToolEndpoints = {
  cursor: "https://downloads.cursor.com/co",
  gitea: "https://dl.gitea.com/gitea-cli",
  npm: "https://registry.npmjs.org",
  githubApi: "https://api.github.com",
  githubWeb: "https://github.com",
  gitlab: "https://gitlab.com",
  antigravityManifests:
    "https://antigravity-cli-auto-updater-974169037036.us-central1.run.app/manifests",
  antigravityPayloads: "https://storage.googleapis.com/antigravity-public/antigravity-cli/",
};

export interface ManagedToolSourceContext {
  readonly feed: UpdateFeed;
  readonly host: ManagedToolHost;
  readonly endpoints: ManagedToolEndpoints;
  readonly compatibility: ManagedToolCompatibility;
}

/** The newest offerable release for this host, ready for `ManagedToolStore.install`. */
export interface ManagedToolRelease {
  readonly offer: ManagedToolOffer;
  readonly plan: ManagedToolInstallPlan;
}

export class ManagedToolSourceError extends Schema.TaggedError<ManagedToolSourceError>()(
  "ManagedToolSourceError",
  {
    tool: Schema.String,
    reason: Schema.Literals([
      "unsupported_platform",
      /** The update feed's configuration (a qualification feed) is incomplete. */
      "feed",
      /** Release metadata that does not decode. */
      "metadata",
      /** Metadata that decodes but names something other than the official release. */
      "identity",
      /** The release has no checksum for this host's asset. */
      "checksum",
    ]),
    cause: Schema.optional(Schema.Defect()),
  },
) {
  override get message(): string {
    return `The ${this.tool} release could not be resolved: ${this.reason}`;
  }
}

export interface ManagedToolSource {
  readonly tool: ManagedToolKey;
  readonly label: string;
  readonly supports: (host: ManagedToolHost) => boolean;
  /** Read-only: never downloads a payload. Null when nothing is offerable. */
  readonly check: (
    context: ManagedToolSourceContext,
  ) => Effect.Effect<ManagedToolRelease | null, ManagedToolSourceError | ManagedToolFetchError>;
}

export const METADATA_LIMIT = 1024 * 1024;
export const PAYLOAD_LIMIT = 512 * 1024 * 1024;

export const escapeRegExp = (text: string) => text.replace(/[.*+?^${}()|[\]\\]/gu, "\\$&");

/**
 * Fetches a JSON document and decodes it with `decode` (a module-level
 * `Schema.decodeEffect(Schema.fromJsonString(...))`), failing with `metadata` when it does not.
 */
export const fetchJson = <A, E>(
  tool: ManagedToolKey,
  context: ManagedToolSourceContext,
  input: {
    readonly url: string;
    readonly redirects: ManagedToolRedirects;
    readonly limit?: number;
    readonly accept?: string;
    readonly decode: (text: string) => Effect.Effect<A, E>;
  },
) =>
  fetchManagedToolMetadata({
    feed: context.feed,
    url: input.url,
    redirects: input.redirects,
    limit: input.limit ?? METADATA_LIMIT,
    ...(input.accept === undefined ? {} : { accept: input.accept }),
  }).pipe(
    Effect.flatMap((bytes) =>
      input
        .decode(Buffer.from(bytes).toString("utf8"))
        .pipe(
          Effect.mapError(
            (cause) => new ManagedToolSourceError({ tool, reason: "metadata", cause }),
          ),
        ),
    ),
  );

export const fetchText = (
  context: ManagedToolSourceContext,
  url: string,
  redirects: ManagedToolRedirects,
) =>
  fetchManagedToolMetadata({ feed: context.feed, url, redirects, limit: METADATA_LIMIT }).pipe(
    Effect.map((bytes) => Buffer.from(bytes).toString("utf8")),
  );

const decodeGithubRelease = Schema.decodeEffect(
  Schema.fromJsonString(
    Schema.Struct({ tag_name: Schema.String, draft: Schema.Boolean, prerelease: Schema.Boolean }),
  ),
);

/** The version of a repository's latest stable GitHub release, from its `<prefix><x.y.z>` tag. */
export const latestGithubVersion = Effect.fn("ManagedToolSource.latestGithubVersion")(function* (
  tool: ManagedToolKey,
  context: ManagedToolSourceContext,
  repository: string,
  tagPrefix: string,
) {
  const release = yield* fetchJson(tool, context, {
    url: `${context.endpoints.githubApi}/repos/${repository}/releases/latest`,
    redirects: "github",
    decode: decodeGithubRelease,
  });
  const version = release.tag_name.startsWith(tagPrefix)
    ? release.tag_name.slice(tagPrefix.length)
    : "";
  if (release.draft || release.prerelease || !/^\d+\.\d+\.\d+$/u.test(version)) {
    return yield* new ManagedToolSourceError({ tool, reason: "identity" });
  }
  return version;
});

/** The SHA-256 digest a release's checksums file lists for `asset`. */
export const releaseChecksum = Effect.fn("ManagedToolSource.releaseChecksum")(function* (
  tool: ManagedToolKey,
  context: ManagedToolSourceContext,
  url: string,
  redirects: ManagedToolRedirects,
  asset: string,
) {
  const sums = parseChecksums(yield* fetchText(context, url, redirects));
  const digest = digestFromHex("sha256", sums.get(asset) ?? "");
  if (digest === null) return yield* new ManagedToolSourceError({ tool, reason: "checksum" });
  return digest;
});
