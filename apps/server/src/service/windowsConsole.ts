import * as HostProcess from "@noli/shared/HostProcess";
import * as Effect from "effect/Effect";

interface ConsoleInput {
  readonly isTTY?: boolean;
  on(event: "error" | "close", listener: () => void): unknown;
  off(event: "error" | "close", listener: () => void): unknown;
  resume(): unknown;
  destroy(): unknown;
}

/**
 * Runs `stop` when this process loses its console on Windows, until the scope closes. Closing the
 * window raises SIGHUP. Ending a scheduled task kills the console's host without any signal, and
 * only a read of the console notices.
 */
export const stopWithWindowsConsole = Effect.fn("windowsConsole.stopWithWindowsConsole")(function* (
  stop: () => void,
  input: ConsoleInput = process.stdin,
) {
  if (!(yield* HostProcess.isWindows) || input.isTTY !== true) return;
  // A failed read ends the stream, and `close` follows.
  const ignore = () => undefined;
  yield* Effect.acquireRelease(
    Effect.sync(() => {
      process.on("SIGHUP", stop);
      input.on("error", ignore);
      input.on("close", stop);
      input.resume();
    }),
    () =>
      Effect.sync(() => {
        process.off("SIGHUP", stop);
        input.off("close", stop);
        // An open read of the console would keep the process alive.
        input.destroy();
      }),
  );
});
