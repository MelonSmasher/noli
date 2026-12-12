import * as ManagedCli from "@noli/source-control-core/server/ManagedCli";
import * as Effect from "effect/Effect";
import * as Layer from "effect/Layer";

import * as ManagedToolStore from "../managedTools/ManagedToolStore.ts";

/** Host CLIs run from the managed releases (port plan 5.4); a damaged release counts as none. */
export const layer = Layer.effect(
  ManagedCli.ManagedCli,
  Effect.gen(function* () {
    const store = yield* ManagedToolStore.ManagedToolStore;
    return ManagedCli.ManagedCli.of({
      resolve: Effect.fn("ServerManagedCli.resolve")(function* (tool: ManagedCli.ManagedCliTool) {
        return yield* store.lease(tool).pipe(
          Effect.map((lease) => lease.executablePath),
          Effect.orElseSucceed(() => null),
        );
      }),
    });
  }),
);
