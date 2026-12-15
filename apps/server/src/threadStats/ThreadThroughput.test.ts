import { describe, expect, it } from "@effect/vitest";
import { ThreadId } from "@noli/contracts";
import * as Effect from "effect/Effect";
import * as Fiber from "effect/Fiber";
import * as Stream from "effect/Stream";

import * as ThreadThroughput from "./ThreadThroughput.ts";

const thread = ThreadId.make("thread-1");
const sample = (
  threadId: string,
  outputTokens: number,
  durationMs: number,
  runId = "run-1",
  attemptId = runId.replace("run", "attempt"),
) => ({
  threadId: ThreadId.make(threadId),
  runId,
  attemptId,
  providerInstanceId: "claude-work",
  model: "claude-opus-5-5-20261101",
  outputTokens,
  durationMs,
});

describe("ThreadThroughput", () => {
  it.effect("keeps the last measurable response", () =>
    Effect.gen(function* () {
      const throughput = yield* ThreadThroughput.make;
      yield* throughput.record(sample("thread-1", 400, 5_000));
      // Too short to measure: the previous rate stays rather than a fabricated one.
      yield* throughput.record(sample("thread-1", 19, 5_000));
      yield* throughput.record(sample("thread-1", 400, 999));
      expect(yield* throughput.latest(thread)).toMatchObject({
        outputTokens: 400,
        durationMs: 5_000,
      });
    }),
  );

  it.effect("drops the rate when the thread moves to another instance or model only", () =>
    Effect.gen(function* () {
      const throughput = yield* ThreadThroughput.make;
      const opus = {
        runId: "run-1",
        attemptId: "attempt-1",
        instance: "claude-work",
        model: "claude-opus-5-5",
      };
      yield* throughput.runSelected(thread, opus);
      yield* throughput.record(sample("thread-1", 400, 5_000));
      // Effort changed; the model did not.
      yield* throughput.selectionChanged(thread, {
        model: "claude-opus-5-5",
        providerSwitched: false,
      });
      yield* throughput.runSelected(thread, opus);
      expect(yield* throughput.latest(thread)).not.toBeNull();
      // The router sent the next run to another account.
      yield* throughput.runSelected(thread, {
        runId: "run-2",
        attemptId: "attempt-2",
        instance: "claude-personal",
        model: "claude-opus-5-5",
      });
      expect(yield* throughput.latest(thread)).toBeNull();
      // A response the old account finishes late is not the new run's rate.
      yield* throughput.record(sample("thread-1", 400, 5_000));
      expect(yield* throughput.latest(thread)).toBeNull();

      yield* throughput.record({
        ...sample("thread-1", 400, 5_000, "run-2"),
        providerInstanceId: "claude-personal",
      });
      yield* throughput.selectionChanged(thread, {
        model: "claude-sonnet-5-5",
        providerSwitched: false,
      });
      expect(yield* throughput.latest(thread)).toBeNull();
    }),
  );

  it.effect("keeps a rate measured before any run was seen until the provider switches", () =>
    Effect.gen(function* () {
      const throughput = yield* ThreadThroughput.make;
      // A server that started mid-run has seen no run for the thread yet.
      yield* throughput.record(sample("thread-1", 400, 5_000));
      yield* throughput.selectionChanged(thread, {
        model: "claude-opus-5-5",
        providerSwitched: false,
      });
      expect(yield* throughput.latest(thread)).not.toBeNull();
      yield* throughput.selectionChanged(thread, {
        model: "gpt-6.3-astra",
        providerSwitched: true,
      });
      expect(yield* throughput.latest(thread)).toBeNull();

      // Once its run is seen it keeps that run's model; a later run that fell back to another
      // model on the same account, with no picker change, does not inherit it.
      const other = ThreadId.make("thread-2");
      yield* throughput.record(sample("thread-2", 400, 5_000));
      yield* throughput.runSelected(other, {
        runId: "run-1",
        attemptId: "attempt-1",
        instance: "claude-work",
        model: "claude-opus-5-5",
      });
      expect(yield* throughput.latest(other)).not.toBeNull();
      // From then on it is compared by model, like any other: the same model keeps it.
      yield* throughput.runSelected(other, {
        runId: "run-2",
        attemptId: "attempt-2",
        instance: "claude-work",
        model: "claude-opus-5-5",
      });
      expect(yield* throughput.latest(other)).not.toBeNull();
      yield* throughput.runSelected(other, {
        runId: "run-3",
        attemptId: "attempt-3",
        instance: "claude-work",
        model: "claude-sonnet-5-5",
      });
      expect(yield* throughput.latest(other)).toBeNull();
      const third = ThreadId.make("thread-3");
      yield* throughput.record(sample("thread-3", 400, 5_000));
      yield* throughput.runSelected(third, {
        runId: "run-2",
        attemptId: "attempt-2",
        instance: "claude-work",
        model: "claude-sonnet-5-5",
      });
      expect(yield* throughput.latest(third)).toBeNull();
      // Nor does a steering restart's new attempt under the same run.
      const fourth = ThreadId.make("thread-4");
      yield* throughput.record(sample("thread-4", 400, 5_000));
      yield* throughput.runSelected(fourth, {
        runId: "run-1",
        attemptId: "attempt-1b",
        instance: "claude-work",
        model: "claude-sonnet-5-5",
      });
      expect(yield* throughput.latest(fourth)).toBeNull();
      // Seen before it names its attempt, the run cannot claim the sample: it waits, then takes
      // the model of its own attempt only.
      const fifth = ThreadId.make("thread-5");
      const run1 = { runId: "run-1", instance: "claude-work" };
      yield* throughput.record(sample("thread-5", 400, 5_000));
      yield* throughput.runSelected(fifth, {
        ...run1,
        attemptId: null,
        model: "claude-sonnet-5-5",
      });
      expect(yield* throughput.latest(fifth)).not.toBeNull();
      yield* throughput.runSelected(fifth, {
        ...run1,
        attemptId: "attempt-1b",
        model: "claude-sonnet-5-5",
      });
      expect(yield* throughput.latest(fifth)).toBeNull();
      // Recorded while the run has not named its attempt, the same holds.
      const sixth = ThreadId.make("thread-6");
      yield* throughput.runSelected(sixth, {
        ...run1,
        attemptId: null,
        model: "claude-sonnet-5-5",
      });
      yield* throughput.record(sample("thread-6", 400, 5_000));
      yield* throughput.runSelected(sixth, {
        ...run1,
        attemptId: "attempt-1b",
        model: "claude-sonnet-5-5",
      });
      expect(yield* throughput.latest(sixth)).toBeNull();
      // Its own attempt named, it takes that attempt's model, and is compared by it from then on.
      const seventh = ThreadId.make("thread-7");
      yield* throughput.runSelected(seventh, {
        ...run1,
        attemptId: null,
        model: "claude-opus-5-5",
      });
      yield* throughput.record(sample("thread-7", 400, 5_000));
      yield* throughput.runSelected(seventh, {
        ...run1,
        attemptId: "attempt-1",
        model: "claude-opus-5-5",
      });
      expect(yield* throughput.latest(seventh)).not.toBeNull();
      // A next run on the same model keeps it, which an unattributed sample would not survive.
      yield* throughput.runSelected(seventh, {
        runId: "run-2",
        attemptId: "attempt-2",
        instance: "claude-work",
        model: "claude-opus-5-5",
      });
      expect(yield* throughput.latest(seventh)).not.toBeNull();
    }),
  );

  it.effect("keeps only the most recently touched threads", () =>
    Effect.gen(function* () {
      const throughput = yield* ThreadThroughput.make;
      // One change per measured thread, and one more for the thread evicted to make room.
      // Started at once, so it is subscribed (waiting on its first change) before any is published.
      const published = yield* throughput.changes.pipe(
        Stream.take(ThreadThroughput.MAX_THROUGHPUT_THREADS + 2),
        Stream.runCollect,
        Effect.forkScoped({ startImmediately: true }),
      );
      for (let index = 0; index <= ThreadThroughput.MAX_THROUGHPUT_THREADS; index++) {
        yield* throughput.record(sample(`thread-${index}`, 100, 2_000));
      }
      // The evicted thread is published too, so its open status bar drops the old rate.
      const ids = yield* Fiber.join(published);
      expect(ids.filter((id) => id === "thread-0")).toHaveLength(2);
      expect(yield* throughput.latest(ThreadId.make("thread-0"))).toBeNull();
      expect(yield* throughput.latest(ThreadId.make("thread-1"))).not.toBeNull();
    }),
  );

  it.effect("drops the rate on the first model change after a run, and not on effort", () =>
    Effect.gen(function* () {
      const throughput = yield* ThreadThroughput.make;
      // The run went to a fallback model; the picker still shows Opus.
      yield* throughput.selectionChanged(thread, {
        model: "claude-opus-5-5",
        providerSwitched: false,
      });
      yield* throughput.runSelected(thread, {
        runId: "run-1",
        attemptId: "attempt-1",
        instance: "claude-work",
        model: "claude-sonnet-5-5",
      });
      yield* throughput.record(sample("thread-1", 400, 5_000));
      // Effort changed on Opus: still the same picker model, so the rate stays.
      yield* throughput.selectionChanged(thread, {
        model: "claude-opus-5-5",
        providerSwitched: false,
      });
      expect(yield* throughput.latest(thread)).not.toBeNull();

      // A thread first seen through its run: switching the model before the next send drops it.
      const other = ThreadId.make("thread-2");
      yield* throughput.runSelected(other, {
        runId: "run-3",
        attemptId: "attempt-3",
        instance: "claude-work",
        model: "claude-opus-5-5",
      });
      yield* throughput.record(sample("thread-2", 400, 5_000, "run-3"));
      yield* throughput.selectionChanged(other, {
        model: "claude-sonnet-5-5",
        providerSwitched: false,
      });
      expect(yield* throughput.latest(other)).toBeNull();
    }),
  );

  it.effect("ignores a response the old model or an earlier run finishes late", () =>
    Effect.gen(function* () {
      const throughput = yield* ThreadThroughput.make;
      const opusRun = {
        runId: "run-1",
        attemptId: "attempt-1",
        instance: "claude-work",
        model: "claude-opus-5-5",
      };
      yield* throughput.runSelected(thread, opusRun);
      yield* throughput.record(sample("thread-1", 400, 5_000));
      // Switched to Sonnet while Opus is still answering; Claude applies it after the turn.
      yield* throughput.selectionChanged(thread, {
        model: "claude-sonnet-5-5",
        providerSwitched: false,
      });
      yield* throughput.record(sample("thread-1", 400, 5_000));
      yield* throughput.runSelected(thread, opusRun);
      expect(yield* throughput.latest(thread)).toBeNull();
      // The next run is on Sonnet, and its responses count again.
      yield* throughput.runSelected(thread, {
        runId: "run-2",
        attemptId: "attempt-2",
        instance: "claude-work",
        model: "claude-sonnet-5-5",
      });
      // Opus's interrupted response, delivered only now, is not Sonnet's rate.
      yield* throughput.record(sample("thread-1", 400, 5_000));
      expect(yield* throughput.latest(thread)).toBeNull();
      yield* throughput.record(sample("thread-1", 400, 5_000, "run-2"));
      expect(yield* throughput.latest(thread)).not.toBeNull();

      // A switch mid-run, then a steering restart: the same run's new attempt counts again, and
      // the interrupted attempt's late response does not.
      yield* throughput.selectionChanged(thread, {
        model: "claude-haiku-5-5",
        providerSwitched: false,
      });
      yield* throughput.runSelected(thread, {
        runId: "run-2",
        attemptId: "attempt-2b",
        instance: "claude-work",
        model: "claude-haiku-5-5",
      });
      yield* throughput.record(sample("thread-1", 400, 5_000, "run-2", "attempt-2"));
      expect(yield* throughput.latest(thread)).toBeNull();
      yield* throughput.record(sample("thread-1", 300, 5_000, "run-2", "attempt-2b"));
      expect(yield* throughput.latest(thread)).toMatchObject({ outputTokens: 300 });

      // A switch before the run's first attempt began stales that attempt, not a later restart.
      const run3 = { runId: "run-3", instance: "claude-work", model: "claude-haiku-5-5" };
      yield* throughput.runSelected(thread, { ...run3, attemptId: null });
      yield* throughput.selectionChanged(thread, {
        model: "claude-opus-5-5",
        providerSwitched: false,
      });
      yield* throughput.runSelected(thread, { ...run3, attemptId: "attempt-3" });
      yield* throughput.record(sample("thread-1", 400, 5_000, "run-3"));
      expect(yield* throughput.latest(thread)).toBeNull();
      yield* throughput.runSelected(thread, { ...run3, attemptId: "attempt-3b" });
      yield* throughput.record(sample("thread-1", 200, 5_000, "run-3", "attempt-3b"));
      expect(yield* throughput.latest(thread)).toMatchObject({ outputTokens: 200 });
    }),
  );
});
