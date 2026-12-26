import { it } from "@effect/vitest";
import type { MeshUpdateStatus } from "@noli/contracts";
import * as Effect from "effect/Effect";
import * as Fiber from "effect/Fiber";
import * as Stream from "effect/Stream";
import * as TestClock from "effect/testing/TestClock";
import { describe, expect } from "vite-plus/test";

import { followUpdate } from "./followUpdate";

const status = (phase: string | null, version = "1.0.0"): MeshUpdateStatus => ({
  v: 1,
  version,
  canUpdate: true,
  ...(phase === null ? {} : { attempt: { phase, to: "1.1.0" } }),
});

/** Answers each ask in turn; an "away" or "refused" answer fails, and the last one repeats. */
const script = (...answers: ReadonlyArray<MeshUpdateStatus | "away" | "refused">) => {
  let asks = 0;
  return {
    asks: () => asks,
    ask: Effect.suspend(() => {
      const answer = answers[Math.min(asks++, answers.length - 1)]!;
      return typeof answer === "string" ? Effect.fail(answer) : Effect.succeed(answer);
    }),
  };
};
const follow = (ask: Effect.Effect<MeshUpdateStatus, string>, known: MeshUpdateStatus | null) =>
  followUpdate({
    ask,
    known,
    whenVisible: Effect.void,
    refused: (error) => error === "refused",
  }).pipe(Stream.runCollect, Effect.result, Effect.forkChild);

describe("followUpdate", () => {
  it.effect("asks once while no update runs", () =>
    Effect.gen(function* () {
      const server = script(status(null));
      const result = yield* Fiber.join(yield* follow(server.ask, null));
      expect(result).toMatchObject({ _tag: "Success", success: [status(null)] });
      expect(server.asks()).toBe(1);
    }),
  );

  it.effect(
    "starts from the accepted answer, so a restart before the first ask loses nothing",
    () =>
      Effect.gen(function* () {
        const done = status(null, "1.1.0");
        const server = script("away", "away", status("health_check", "1.1.0"), done);
        const fiber = yield* follow(server.ask, status("starting"));
        yield* TestClock.adjust("2 minutes");
        expect(yield* Fiber.join(fiber)).toMatchObject({
          _tag: "Success",
          success: [status("starting"), status("health_check", "1.1.0"), done],
        });
      }),
  );

  it.effect("ends when the server keeps refusing this device", () =>
    Effect.gen(function* () {
      const server = script("refused");
      const fiber = yield* follow(server.ask, status("downloading"));
      yield* TestClock.adjust("1 minute");
      expect(yield* Fiber.join(fiber)).toMatchObject({ _tag: "Failure", failure: "refused" });
      expect(server.asks()).toBe(3);
    }),
  );

  it.effect("waits out a long first start, asking less often, then gives up", () =>
    Effect.gen(function* () {
      const server = script("away");
      const fiber = yield* follow(server.ask, status("restarting"));
      yield* TestClock.adjust("15 minutes");
      expect(fiber.pollUnsafe()).toBeUndefined();
      expect(server.asks()).toBeLessThan(40);
      yield* TestClock.adjust("10 minutes");
      expect(yield* Fiber.join(fiber)).toMatchObject({ _tag: "Failure", failure: "away" });
    }),
  );
});
