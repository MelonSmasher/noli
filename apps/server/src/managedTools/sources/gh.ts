/**
 * `gh` from the `cli/cli` GitHub release, verified against `gh_<v>_checksums.txt`. The macOS
 * build ships only as a `.zip`; Linux as a `.tar.gz`. Both hold one `gh_<v>_<os>_<arch>/` folder.
 */
import * as Effect from "effect/Effect";

import { makeOffer } from "../offer.ts";
import {
  escapeRegExp,
  executableName,
  latestGithubVersion,
  type ManagedToolSource,
  ManagedToolSourceError,
  managedToolTarget,
  type ManagedToolTarget,
  PAYLOAD_LIMIT,
  releaseChecksum,
} from "./common.ts";

const TOOL = "gh";
const REPOSITORY = "cli/cli";

const ASSETS: Record<
  ManagedToolTarget,
  { readonly suffix: string; readonly format: "tar.gz" | "zip" }
> = {
  "linux-x64": { suffix: "linux_amd64", format: "tar.gz" },
  "linux-arm64": { suffix: "linux_arm64", format: "tar.gz" },
  "darwin-x64": { suffix: "macOS_amd64", format: "zip" },
  "darwin-arm64": { suffix: "macOS_arm64", format: "zip" },
  "win32-x64": { suffix: "windows_amd64", format: "zip" },
  "win32-arm64": { suffix: "windows_arm64", format: "zip" },
};

export const ghSource: ManagedToolSource = {
  tool: TOOL,
  label: "GitHub CLI",
  supports: (host) => managedToolTarget(host) !== null,
  check: Effect.fn("ManagedToolSource.gh")(function* (context) {
    const host = managedToolTarget(context.host);
    if (host === null) {
      return yield* new ManagedToolSourceError({ tool: TOOL, reason: "unsupported_platform" });
    }
    const version = yield* latestGithubVersion(TOOL, context, REPOSITORY, "v");
    if (!context.compatibility.offerable(TOOL, version)) return null;
    const { suffix, format } = ASSETS[host];
    const name = `gh_${version}_${suffix}`;
    // The Windows zip has no folder of its own.
    const top = host.startsWith("win32-") ? null : name;
    const asset = `${name}.${format}`;
    const base = `${context.endpoints.githubWeb}/${REPOSITORY}/releases/download/v${version}`;
    const digest = yield* releaseChecksum(
      TOOL,
      context,
      `${base}/gh_${version}_checksums.txt`,
      "github",
      asset,
    );
    const url = `${base}/${asset}`;
    const offer = makeOffer(TOOL, version, [url, Buffer.from(digest.value).toString("hex")]);
    const escaped = escapeRegExp(version);
    return {
      offer,
      plan: {
        tool: TOOL,
        version,
        offerId: offer.id,
        source: "github",
        feed: context.feed,
        url,
        redirects: "github",
        digest,
        maxBytes: PAYLOAD_LIMIT,
        payload: { _tag: "Archive", format, top },
        executable: executableName(host, top === null ? "bin/gh" : `${top}/bin/gh`),
        // The first line also names the build date, which the release does not publish.
        versionOutput: new RegExp(
          `^gh version ${escaped} \\(\\d{4}-\\d{2}-\\d{2}\\)\\nhttps://github\\.com/cli/cli/releases/tag/v${escaped}$`,
          "u",
        ),
      },
    };
  }),
};
