/**
 * `glab` from the `gitlab-org/cli` GitLab release, served from the project's generic package
 * registry with the release's `checksums.txt`. The archives hold `bin/glab` at their root.
 */
import { compareSemverVersions } from "@noli/shared/semver";
import * as Effect from "effect/Effect";
import * as Schema from "effect/Schema";

import { makeOffer } from "../offer.ts";
import { newestOfferable } from "../toolCompatibility.ts";
import {
  escapeRegExp,
  executableName,
  fetchJson,
  type ManagedToolSource,
  ManagedToolSourceError,
  managedToolTarget,
  type ManagedToolTarget,
  PAYLOAD_LIMIT,
  releaseChecksum,
} from "./common.ts";

const TOOL = "glab";
const PROJECT = "gitlab-org%2Fcli";
const RELEASES_LIMIT = 4 * 1024 * 1024;

const SUFFIXES: Record<ManagedToolTarget, string> = {
  "linux-x64": "linux_amd64",
  "linux-arm64": "linux_arm64",
  "darwin-x64": "darwin_amd64",
  "darwin-arm64": "darwin_arm64",
  "win32-x64": "windows_amd64",
  "win32-arm64": "windows_arm64",
};

const decodeReleases = Schema.decodeEffect(
  Schema.fromJsonString(
    Schema.Array(Schema.Struct({ tag_name: Schema.String, upcoming_release: Schema.Boolean })),
  ),
);

export const glabSource: ManagedToolSource = {
  tool: TOOL,
  label: "GitLab CLI",
  supports: (host) => managedToolTarget(host) !== null,
  check: Effect.fn("ManagedToolSource.glab")(function* (context) {
    const host = managedToolTarget(context.host);
    if (host === null) {
      return yield* new ManagedToolSourceError({ tool: TOOL, reason: "unsupported_platform" });
    }
    const api = `${context.endpoints.gitlab}/api/v4/projects/${PROJECT}`;
    // GitLab's latest-release permalink redirects; the newest page of the list does not.
    const releases = yield* fetchJson(TOOL, context, {
      url: `${api}/releases?per_page=20`,
      redirects: "none",
      limit: RELEASES_LIMIT,
      decode: decodeReleases,
    });
    const versions = releases
      .filter((release) => !release.upcoming_release && /^v\d+\.\d+\.\d+$/u.test(release.tag_name))
      .map((release) => release.tag_name.slice(1));
    const latest = versions.toSorted((left, right) => compareSemverVersions(right, left))[0];
    if (latest === undefined) {
      return yield* new ManagedToolSourceError({ tool: TOOL, reason: "identity" });
    }
    const version = newestOfferable(context.compatibility, TOOL, versions, latest);
    if (version === null) return null;
    const format = host.startsWith("win32-") ? "zip" : "tar.gz";
    const asset = `glab_${version}_${SUFFIXES[host]}.${format}`;
    const base = `${api}/packages/generic/glab/${version}`;
    const digest = yield* releaseChecksum(TOOL, context, `${base}/checksums.txt`, "none", asset);
    const url = `${base}/${asset}`;
    const offer = makeOffer(TOOL, version, [url, Buffer.from(digest.value).toString("hex")]);
    return {
      offer,
      plan: {
        tool: TOOL,
        version,
        offerId: offer.id,
        source: "gitlab",
        feed: context.feed,
        url,
        redirects: "none",
        digest,
        maxBytes: PAYLOAD_LIMIT,
        payload: { _tag: "Archive", format, top: null },
        executable: executableName(host, "bin/glab"),
        // glab also prints its build commit, which the package registry does not name.
        versionOutput: new RegExp(`^glab ${escapeRegExp(version)} \\([0-9a-f]{7,40}\\)$`, "u"),
      },
    };
  }),
};
