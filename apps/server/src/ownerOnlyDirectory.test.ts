import * as NodeServices from "@effect/platform-node/NodeServices";
import { assert, it } from "@effect/vitest";
import * as HostProcess from "@noli/shared/HostProcess";
import * as Effect from "effect/Effect";
import * as FileSystem from "effect/FileSystem";

import { makeOwnerOnly, WindowsTool } from "./ownerOnlyDirectory.ts";

const SID = "S-1-5-21-3623811015-3361044348-30300820-1013";

it.layer(NodeServices.layer)("makeOwnerOnly", (it) => {
  it.effect("sets the mode where there are modes", () =>
    Effect.gen(function* () {
      const fs = yield* FileSystem.FileSystem;
      const directory = yield* fs.makeTempDirectoryScoped();
      yield* fs.chmod(directory, 0o755);
      yield* makeOwnerOnly(directory);
      assert.strictEqual((yield* fs.stat(directory)).mode & 0o777, 0o700);
    }),
  );

  it.effect("on Windows drops inherited access and grants the user alone, by SID", () =>
    Effect.gen(function* () {
      const calls: Array<ReadonlyArray<string>> = [];
      const directory = String.raw`C:\Users\Zoë "Z" Müller\.noli\userdata\mesh`;
      yield* makeOwnerOnly(directory).pipe(
        Effect.andThen(makeOwnerOnly(directory)),
        Effect.provideService(HostProcess.Platform, "win32"),
        Effect.provideService(WindowsTool, (tool, args) =>
          Effect.sync(() => {
            calls.push([tool, ...args]);
            return tool === "whoami.exe" ? `"box\\o""brien, s-1-5","${SID}"\r\n` : "";
          }),
        ),
      );
      const acl = [
        ["icacls.exe", directory, "/inheritance:r", "/grant:r", `*${SID}:(OI)(CI)F`],
        ["icacls.exe", directory, "/setowner", `*${SID}`],
      ];
      // The user is looked up once per process.
      assert.deepStrictEqual(calls, [["whoami.exe", "/user", "/fo", "csv", "/nh"], ...acl, ...acl]);
    }),
  );

  it.effect("on Windows never grants a name it could not read as a SID", () =>
    Effect.gen(function* () {
      const calls: Array<string> = [];
      yield* makeOwnerOnly("C:\\state").pipe(
        Effect.provideService(HostProcess.Platform, "win32"),
        Effect.provideService(WindowsTool, (tool) =>
          Effect.sync(() => {
            calls.push(tool);
            return '"box\\user","Everyone"\r\n';
          }),
        ),
      );
      assert.deepStrictEqual(calls, ["whoami.exe"]);
    }),
  );
});
