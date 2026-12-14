/**
 * The version ceiling (port plan §5.4, workstream VC): a managed tool is offered only at a version
 * the fork's own table rates `supported`, and, for the provider CLIs, that upstream's bundled
 * model manifest also rates `supported` (its floors and withdrawals). Every range in the fork's
 * table is closed above at the newest version the fork has qualified.
 */
import { compareSemverVersions } from "@noli/shared/semver";
import * as Schema from "effect/Schema";

import { BUNDLED_MODEL_MANIFEST } from "../provider/ModelManifest.ts";
import {
  type ProviderCompatibilityPolicy,
  ProviderCompatibilityPolicy as Policy,
  resolveProviderCompatibility,
} from "../provider/providerCompatibility.ts";
import toolCompatibilityJson from "./tool-compatibility.json" with { type: "json" };

export type ManagedToolKey = "claude-code" | "codex" | "antigravity" | "gh" | "glab" | "opencode";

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
  /** The newest qualified version: the highest `<=` bound of a supported range. */
  readonly ceiling: (tool: ManagedToolKey) => string | null;
  readonly offerable: (tool: ManagedToolKey, version: string) => boolean;
}

export function makeToolCompatibility(
  table: ReadonlyArray<ProviderCompatibilityPolicy>,
  upstream: ReadonlyArray<ProviderCompatibilityPolicy> | undefined,
): ManagedToolCompatibility {
  return {
    ceiling: (tool) => {
      let ceiling: string | null = null;
      for (const policy of table) {
        if (policy.driver !== tool) continue;
        for (const entry of policy.ranges) {
          if (entry.status !== "supported") continue;
          for (const match of entry.range.matchAll(/<=v?(\d+\.\d+\.\d+)/gu)) {
            const bound = match[1]!;
            if (ceiling === null || compareSemverVersions(bound, ceiling) > 0) ceiling = bound;
          }
        }
      }
      return ceiling;
    },
    offerable: (tool, version) => {
      if (resolveProviderCompatibility(table, tool, version)?.status !== "supported") return false;
      const driver = UPSTREAM_DRIVER[tool];
      return (
        driver === undefined ||
        resolveProviderCompatibility(upstream, driver, version)?.status === "supported"
      );
    },
  };
}

export const BUNDLED_TOOL_COMPATIBILITY = makeToolCompatibility(
  TOOL_COMPATIBILITY,
  BUNDLED_MODEL_MANIFEST.compatibility,
);

/** The newest of `versions` that is offerable; for sources that list every release (npm). */
export function newestOfferable(
  compatibility: ManagedToolCompatibility,
  tool: ManagedToolKey,
  versions: Iterable<string>,
): string | null {
  return (
    [...versions]
      .filter((version) => /^\d+\.\d+\.\d+$/u.test(version))
      .toSorted((left, right) => compareSemverVersions(right, left))
      .find((version) => compatibility.offerable(tool, version)) ?? null
  );
}

/**
 * For sources that name only their latest release but can fetch any tag (GitHub, GitLab): the
 * latest when it is at or under the ceiling, else the ceiling's own release.
 */
export function cappedVersion(
  compatibility: ManagedToolCompatibility,
  tool: ManagedToolKey,
  latest: string,
): string | null {
  const ceiling = compatibility.ceiling(tool);
  if (ceiling === null) return null;
  const candidate = compareSemverVersions(latest, ceiling) > 0 ? ceiling : latest;
  return compatibility.offerable(tool, candidate) ? candidate : null;
}
