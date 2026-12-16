import type { ProviderUsageReader } from "@noli/provider-core/server/usage";
import {
  awaitOpenCodeUsageCachePersisted,
  openCodeUsageReader,
  type OpenCodeUsageReaderEnv,
} from "@noli/provider-opencode/server/usage";
import * as Effect from "effect/Effect";
import * as Path from "effect/Path";

import { opencodeManagedHome } from "../managedHomes.ts";
import type { OpenCodeManagedSettings } from "./OpenCodeSettings.ts";

const upstream = openCodeUsageReader as Extract<typeof openCodeUsageReader, { kind: "scan" }>;

/**
 * OpenCode's token scan, over each instance's managed data folder only: never the user's own
 * `~/.local/share/opencode`. Custom endpoints report no usage windows, so there is nothing else.
 */
export const managedOpenCodeUsageReader: Extract<
  ProviderUsageReader<OpenCodeManagedSettings, OpenCodeUsageReaderEnv>,
  { readonly kind: "scan" }
> = {
  kind: "scan",
  provider: "opencode",
  awaitPersisted: awaitOpenCodeUsageCachePersisted,
  scan: Effect.fn("managedOpenCodeUsageReader.scan")(function* (input) {
    const { stateDir } = input;
    if (stateDir === undefined) return [];
    const path = yield* Path.Path;
    return yield* upstream.scan({
      ...input,
      instances: input.instances.map((instance) => ({
        instanceId: instance.instanceId,
        config: undefined,
        configured: instance.configured,
        environment: {
          OPENCODE_DATA_DIR: path.join(
            opencodeManagedHome(path, stateDir, instance.instanceId).data,
            "opencode",
          ),
        },
      })),
    });
  }),
};
