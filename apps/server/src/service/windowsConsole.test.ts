// oxlint-disable effecttsgo/node-builtin-import -- a stand-in console is a node stream.
import * as NodeStream from "node:stream";

import { describe, expect, it } from "@effect/vitest";
import * as HostProcess from "@noli/shared/HostProcess";
import * as Effect from "effect/Effect";

import { stopWithWindowsConsole } from "./windowsConsole.ts";

const consoleInput = (isTTY = true) =>
  Object.assign(new NodeStream.PassThrough(), { isTTY }) as NodeStream.PassThrough & {
    isTTY: boolean;
  };

const watch = (platform: NodeJS.Platform, input: ReturnType<typeof consoleInput>) => {
  let stops = 0;
  return stopWithWindowsConsole(() => void stops++, input).pipe(
    Effect.as(() => stops),
    Effect.provideService(HostProcess.Platform, platform),
  );
};

const closed = (input: NodeStream.PassThrough) =>
  Effect.callback<void>((resume) => {
    input.once("close", () => resume(Effect.void));
    input.destroy(new Error("read EOF"));
  });

describe("stopWithWindowsConsole", () => {
  it.effect("stops the server when a read says the console is gone", () =>
    Effect.gen(function* () {
      const input = consoleInput();
      const stops = yield* watch("win32", input);
      expect(stops()).toBe(0);
      yield* closed(input);
      expect(stops()).toBe(1);
    }).pipe(Effect.scoped),
  );

  it.effect("lets go of the console without stopping when the server stops by itself", () =>
    Effect.gen(function* () {
      const input = consoleInput();
      const stops = yield* watch("win32", input).pipe(Effect.scoped);
      expect(input.destroyed).toBe(true);
      expect(stops()).toBe(0);
    }),
  );

  it.effect("leaves other systems, and a server started without a console, alone", () =>
    Effect.gen(function* () {
      for (const [platform, isTTY] of [
        ["linux", true],
        ["win32", false],
      ] as const) {
        const input = consoleInput(isTTY);
        const stops = yield* watch(platform, input);
        expect(input.listenerCount("close")).toBe(consoleInput().listenerCount("close"));
        expect(stops()).toBe(0);
      }
    }).pipe(Effect.scoped),
  );
});
