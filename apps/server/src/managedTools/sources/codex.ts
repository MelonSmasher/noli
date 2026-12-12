/**
 * Codex from its GitHub release's `codex-package-<target>.tar.gz`, verified against the release's
 * `codex-package_SHA256SUMS`, as `CodexInstallation.ts` installs it today: the package carries
 * `bin/codex-code-mode-host` and `codex-path/rg`, which the fork requires (port plan §5.4, C7).
 */
import * as Effect from "effect/Effect";

import { makeOffer } from "../offer.ts";
import { cappedVersion } from "../toolCompatibility.ts";
import {
  latestGithubVersion,
  type ManagedToolSource,
  ManagedToolSourceError,
  managedToolTarget,
  type ManagedToolTarget,
  releaseChecksum,
} from "./common.ts";

const TOOL = "codex";
const REPOSITORY = "openai/codex";
const TAG_PREFIX = "rust-v";
const CHECKSUMS = "codex-package_SHA256SUMS";
// Current packages are about 200 MB.
const MAX_BYTES = 1024 * 1024 * 1024;

const TARGETS: Record<ManagedToolTarget, string> = {
  "linux-x64": "x86_64-unknown-linux-musl",
  "darwin-arm64": "aarch64-apple-darwin",
};

export const codexSource: ManagedToolSource = {
  tool: TOOL,
  label: "Codex",
  supports: (host) => managedToolTarget(host) !== null,
  check: Effect.fn("ManagedToolSource.codex")(function* (context) {
    const host = managedToolTarget(context.host);
    if (host === null) {
      return yield* new ManagedToolSourceError({ tool: TOOL, reason: "unsupported_platform" });
    }
    const latest = yield* latestGithubVersion(TOOL, context, REPOSITORY, TAG_PREFIX);
    const version = cappedVersion(context.compatibility, TOOL, latest);
    if (version === null) return null;
    const target = TARGETS[host];
    const asset = `codex-package-${target}.tar.gz`;
    const base = `${context.endpoints.githubWeb}/${REPOSITORY}/releases/download/${TAG_PREFIX}${version}`;
    const digest = yield* releaseChecksum(TOOL, context, `${base}/${CHECKSUMS}`, "github", asset);
    const url = `${base}/${asset}`;
    const offer = makeOffer(TOOL, version, [url, Buffer.from(digest.value).toString("hex")]);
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
        maxBytes: MAX_BYTES,
        payload: { _tag: "Archive", format: "tar.gz", top: null },
        executable: "bin/codex",
        companions: ["bin/codex-code-mode-host", "codex-path/rg"],
        manifest: {
          path: "codex-package.json",
          fields: { layoutVersion: 1, version, target, entrypoint: "bin/codex" },
        },
        versionOutput: `codex-cli ${version}`,
      },
    };
  }),
};
