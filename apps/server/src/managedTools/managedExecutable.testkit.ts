import type { ManagedToolsState } from "@noli/contracts";
import * as Effect from "effect/Effect";
import * as Layer from "effect/Layer";
import * as SubscriptionRef from "effect/SubscriptionRef";

import {
  MANAGED_PROVIDER_EXECUTABLES,
  type ManagedProviderTool,
  ManagedToolsStateRef,
} from "./managedExecutable.ts";
import * as ManagedToolStore from "./ManagedToolStore.ts";

/**
 * For tests that build drivers without running a tool: every tool is installed at `version`, its
 * lease and `current` path name `<root>/<tool>/current`, and nothing is offered.
 */
export const layerManagedToolsTest = (
  options: { readonly root?: string; readonly version?: string } = {},
) => {
  const root = options.root ?? "/managed";
  const version = options.version ?? "1.0.0";
  const currentDirectory = (tool: string) => `${root}/${tool}/current`;
  const release = (tool: string): ManagedToolStore.ManagedToolProvenance => ({
    tool,
    version,
    release: `${version}-00000000-0000-4000-8000-000000000000`,
    source: "test",
    url: `https://example.invalid/${tool}/${version}`,
    digest: "sha256-AAAA",
    offerId: "0".repeat(32),
    executable:
      tool in MANAGED_PROVIDER_EXECUTABLES
        ? MANAGED_PROVIDER_EXECUTABLES[tool as ManagedProviderTool]
        : tool,
    sha256: "0".repeat(64),
  });
  return Layer.merge(
    Layer.mock(ManagedToolStore.ManagedToolStore)({
      inspect: (tool) =>
        Effect.succeed({ _tag: "Ready" as const, active: release(tool), previous: null }),
      lease: (tool) =>
        Effect.succeed({
          release: release(tool),
          directory: currentDirectory(tool),
          executablePath: `${currentDirectory(tool)}/${release(tool).executable}`,
        }),
      currentDirectory,
      syncCurrent: () => Effect.void,
    }),
    Layer.effect(
      ManagedToolsStateRef,
      SubscriptionRef.make<ManagedToolsState>({ automaticChecks: true, tools: [] }),
    ),
  );
};
