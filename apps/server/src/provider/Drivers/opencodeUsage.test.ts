import * as NodeServices from "@effect/platform-node/NodeServices";
import { describe, expect, it } from "@effect/vitest";
import { AccountId, accountInstanceId, DEFAULT_SERVER_SETTINGS } from "@noli/contracts";
import * as Effect from "effect/Effect";
import * as FileSystem from "effect/FileSystem";
import * as Path from "effect/Path";

import { managedOpenCodeUsageReader as reader } from "./opencodeUsage.ts";

describe("managedOpenCodeUsageReader", () => {
  it.effect("scans each instance's managed data folder, never the user's own", () =>
    Effect.gen(function* () {
      const fileSystem = yield* FileSystem.FileSystem;
      const path = yield* Path.Path;
      const stateDir = yield* fileSystem.realPath(yield* fileSystem.makeTempDirectoryScoped());
      const instanceId = accountInstanceId(AccountId.make("00000000-0000-4000-8000-000000000001"));
      const dataDir = path.join(stateDir, "providers", "opencode", instanceId, "data", "opencode");
      yield* fileSystem.makeDirectory(dataDir, { recursive: true });
      const scan = (dir: string | undefined) =>
        reader.scan({
          instances: [
            {
              instanceId,
              config: undefined,
              // A host whose own OpenCode data lives elsewhere.
              environment: {
                HOME: "/home/user",
                XDG_DATA_HOME: "/home/user/.local/share",
                OPENCODE_DATA_DIR: "/home/user/opencode-data",
              },
              configured: true,
            },
          ],
          settings: DEFAULT_SERVER_SETTINGS,
          windowStartMs: 0,
          retentionCutoffMs: 0,
          awaitRefresh: true,
          ...(dir === undefined ? {} : { stateDir: dir }),
        });

      expect((yield* scan(stateDir)).map((source) => source.dir)).toEqual([dataDir]);
      yield* reader.awaitPersisted?.(stateDir) ?? Effect.void;
      // Without Noli's state folder there is no managed data to read.
      expect(yield* scan(undefined)).toEqual([]);
    }).pipe(Effect.scoped, Effect.provide(NodeServices.layer)),
  );
});
