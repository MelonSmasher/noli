import * as HostProcess from "@noli/shared/HostProcess";
import * as ManagedCli from "@noli/source-control-core/server/ManagedCli";
import type { SourceControlProcessInput } from "@noli/source-control-core/server/SourceControlHost";
import * as Effect from "effect/Effect";
import * as Layer from "effect/Layer";
import * as Path from "effect/Path";

import * as ForgeProfiles from "../forge/ForgeProfiles.ts";
import * as ManagedToolStore from "../managedTools/ManagedToolStore.ts";

/**
 * Host CLIs run from the managed releases (port plan 5.4); a damaged release counts as none. Each
 * run gets its forge account's profile, or this machine's own login when none is bound.
 */
export const make = Effect.gen(function* () {
  const store = yield* ManagedToolStore.ManagedToolStore;
  const profiles = yield* ForgeProfiles.ForgeProfiles;
  const path = yield* Path.Path;
  const inherited = yield* HostProcess.Environment;
  const platform = yield* HostProcess.Platform;
  return ManagedCli.ManagedCli.of({
    resolve: Effect.fn("ServerManagedCli.resolve")(function* (tool: ManagedCli.ManagedCliTool) {
      return yield* store.lease(tool).pipe(
        Effect.map((lease) => lease.executablePath),
        Effect.orElseSucceed(() => null),
      );
    }),
    environment: Effect.fn("ServerManagedCli.environment")(function* (
      tool: ManagedCli.ManagedCliTool,
      input: SourceControlProcessInput,
    ) {
      const profile = yield* profiles.select(tool, input);
      return profile === null
        ? ForgeProfiles.ownLoginEnvironment(tool, input.env)
        : ForgeProfiles.profileEnvironment({
            path,
            profile,
            tool,
            inherited,
            platform,
            env: input.env,
          });
    }),
  });
});

export const layer = Layer.effect(ManagedCli.ManagedCli, make).pipe(
  Layer.provide(ForgeProfiles.layer),
);
