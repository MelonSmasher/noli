/**
 * Which versions a managed tool is offered at (owner, 2026-12-21; port plan §5.4). As upstream does, a
 * release is offered unless the fork's table or, for the provider CLIs, upstream's bundled model
 * manifest rates it `broken` or `unsupported`. Nothing caps a tool at a qualified version. The
 * profile CLIs, whose sources name no latest release, pin theirs as a closed supported range.
 */
import type { ManagedToolKey } from "@noli/contracts";
import { compareSemverVersions } from "@noli/shared/semver";
import * as Schema from "effect/Schema";

import { BUNDLED_MODEL_MANIFEST } from "../provider/ModelManifest.ts";
import {
  type ProviderCompatibilityPolicy,
  ProviderCompatibilityPolicy as Policy,
  resolveProviderCompatibility,
} from "../provider/providerCompatibility.ts";
import toolCompatibilityJson from "./tool-compatibility.json" with { type: "json" };

export type { ManagedToolKey };

/** The upstream provider driver whose compatibility data also applies to a tool. */
const UPSTREAM_DRIVER: Partial<Record<ManagedToolKey, string>> = {
  "claude-code": "claudeAgent",
  codex: "codex",
  antigravity: "antigravity",
  opencode: "opencode",
};

export const TOOL_COMPATIBILITY: ReadonlyArray<ProviderCompatibilityPolicy> =
  Schema.decodeUnknownSync(Schema.Array(Policy))(toolCompatibilityJson);

export interface ManagedToolCompatibility {
  /** A pinned tool's version: the highest `<=` bound of a supported range. */
  readonly pinnedVersion: (tool: ManagedToolKey) => string | null;
  readonly offerable: (tool: ManagedToolKey, version: string) => boolean;
}

const STABLE = /^\d+\.\d+\.\d+$/u;
const withheld = (status: string | undefined) => status === "broken" || status === "unsupported";

export function makeToolCompatibility(
  table: ReadonlyArray<ProviderCompatibilityPolicy>,
  upstream: ReadonlyArray<ProviderCompatibilityPolicy> | undefined,
): ManagedToolCompatibility {
  return {
    pinnedVersion: (tool) => {
      let pinned: string | null = null;
      for (const policy of table) {
        if (policy.driver !== tool) continue;
        for (const entry of policy.ranges) {
          if (entry.status !== "supported") continue;
          for (const match of entry.range.matchAll(/<=v?(\d+\.\d+\.\d+)/gu)) {
            const bound = match[1]!;
            if (pinned === null || compareSemverVersions(bound, pinned) > 0) pinned = bound;
          }
        }
      }
      return pinned;
    },
    offerable: (tool, version) => {
      // A prerelease or build string rates `unknown`, which would otherwise pass.
      if (!STABLE.test(version)) return false;
      if (withheld(resolveProviderCompatibility(table, tool, version)?.status)) return false;
      const driver = UPSTREAM_DRIVER[tool];
      return (
        driver === undefined ||
        !withheld(resolveProviderCompatibility(upstream, driver, version)?.status)
      );
    },
  };
}

export const BUNDLED_TOOL_COMPATIBILITY = makeToolCompatibility(
  TOOL_COMPATIBILITY,
  BUNDLED_MODEL_MANIFEST.compatibility,
);

/**
 * The newest offerable version, never above `latest`: the release the publisher marks current
 * (npm's `latest` dist-tag, the newest GitLab release), so another channel's build is not offered.
 */
export function newestOfferable(
  compatibility: ManagedToolCompatibility,
  tool: ManagedToolKey,
  versions: Iterable<string>,
  latest: string,
): string | null {
  // A non-semver bound would compare as text and let every version through.
  if (!STABLE.test(latest)) return null;
  return (
    [...versions]
      .filter((version) => STABLE.test(version) && compareSemverVersions(version, latest) <= 0)
      .toSorted((left, right) => compareSemverVersions(right, left))
      .find((version) => compatibility.offerable(tool, version)) ?? null
  );
}
