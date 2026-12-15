import {
  isMeasurableThroughput,
  type ThreadId,
  type ThreadThroughput as ThreadThroughputSample,
} from "@noli/contracts";
import * as Context from "effect/Context";
import * as DateTime from "effect/DateTime";
import * as Effect from "effect/Effect";
import * as Layer from "effect/Layer";
import * as PubSub from "effect/PubSub";
import * as Ref from "effect/Ref";
import * as Stream from "effect/Stream";

/** Threads tracked; the least recently touched go first. */
export const MAX_THROUGHPUT_THREADS = 512;

/** What a thread's active run ran on: the instance it routed to and the model it selected. */
export interface RunSelection {
  readonly runId: string;
  /** The run's active attempt; a steering restart starts another under the same run. */
  readonly attemptId: string | null;
  readonly instance: string;
  readonly model: string;
}

interface Entry {
  /** The latest run seen for the thread, if any since the server started. */
  readonly run: RunSelection | null;
  /** The model the thread's picker last showed, if seen since the server started. */
  readonly pickerModel: string | null;
  /**
   * An attempt whose responses no longer count: the model changed while it ran (Claude applies
   * the switch after the turn), so its late responses would bring back the old model's rate. A
   * restart under the same run is another attempt, whose responses count again.
   */
  readonly stale: { readonly runId: string; readonly attemptId: string | null } | null;
  readonly sample: {
    readonly value: ThreadThroughputSample;
    readonly instance: string;
    /** The run and attempt that produced it, which name its model once seen. */
    readonly runId: string;
    readonly attemptId: string;
    /** The model selected when it was measured; null when no run had been seen. */
    readonly selectedModel: string | null;
  } | null;
}

/**
 * Each thread's latest measured model response, in memory only: a restart starts every thread
 * without a rate. A response too short to measure keeps the previous sample. A sample is dropped
 * when the thread moves to another instance or model, and kept when only options (effort) change.
 */
export class ThreadThroughput extends Context.Service<
  ThreadThroughput,
  {
    readonly record: (sample: {
      readonly threadId: ThreadId;
      /** The run and attempt the response belongs to. */
      readonly runId: string;
      readonly attemptId: string;
      /** The provider instance that produced the response. */
      readonly providerInstanceId: string;
      readonly model: string;
      readonly outputTokens: number;
      readonly durationMs: number;
    }) => Effect.Effect<void>;
    /** A run of the thread started or changed; a sample from another instance or model goes. */
    readonly runSelected: (threadId: ThreadId, run: RunSelection) => Effect.Effect<void>;
    /** The thread's selection changed; a sample of another model, or any after a provider switch, goes. */
    readonly selectionChanged: (
      threadId: ThreadId,
      change: { readonly model: string; readonly providerSwitched: boolean },
    ) => Effect.Effect<void>;
    readonly latest: (threadId: ThreadId) => Effect.Effect<ThreadThroughputSample | null>;
    readonly changes: Stream.Stream<ThreadId>;
  }
>()("noli/threadStats/ThreadThroughput") {}

/**
 * A sample that still describes the thread once a run is seen: same instance and model. One
 * measured before any run was seen takes its own attempt's model, and goes once another starts.
 */
const sampleFor = (sample: Entry["sample"], run: RunSelection): Entry["sample"] => {
  if (sample === null || sample.instance !== run.instance) return null;
  if (sample.selectedModel === null) {
    if (sample.runId !== run.runId) return null;
    // Until the run names its attempt, it cannot say whether the sample is that attempt's.
    if (run.attemptId === null) return sample;
    return run.attemptId === sample.attemptId ? { ...sample, selectedModel: run.model } : null;
  }
  return sample.selectedModel === run.model ? sample : null;
};

const isStale = (entry: Entry) =>
  entry.run !== null &&
  entry.stale !== null &&
  entry.stale.runId === entry.run.runId &&
  (entry.stale.attemptId === null || entry.stale.attemptId === entry.run.attemptId);

export const make = Effect.gen(function* () {
  const entries = yield* Ref.make(new Map<ThreadId, Entry>());
  const changes = yield* PubSub.unbounded<ThreadId>();

  /**
   * Replaces a thread's entry, keeping the map bounded, and publishes every thread whose sample
   * changed, including any evicted with one, so an open status bar drops it too.
   */
  const update = (threadId: ThreadId, next: (entry: Entry) => Entry) =>
    Ref.modify(entries, (current) => {
      const entry = current.get(threadId) ?? {
        run: null,
        pickerModel: null,
        stale: null,
        sample: null,
      };
      const updated = next(entry);
      // Most run updates change nothing here; they leave the map as it is.
      if (
        current.has(threadId) &&
        updated.sample === entry.sample &&
        updated.pickerModel === entry.pickerModel &&
        updated.stale === entry.stale &&
        updated.run?.runId === entry.run?.runId &&
        updated.run?.attemptId === entry.run?.attemptId &&
        updated.run?.instance === entry.run?.instance &&
        updated.run?.model === entry.run?.model
      ) {
        return [[] as ReadonlyArray<ThreadId>, current] as const;
      }
      const map = new Map(current);
      // Reinserted last, so the first key is always the least recently touched thread.
      map.delete(threadId);
      map.set(threadId, updated);
      // Only a changed rate is news; a sample taking its run's model reads the same.
      const changed: Array<ThreadId> =
        updated.sample?.value === entry.sample?.value ? [] : [threadId];
      for (const [oldest, evicted] of map) {
        if (map.size <= MAX_THROUGHPUT_THREADS) break;
        map.delete(oldest);
        if (evicted.sample !== null) changed.push(oldest);
      }
      return [changed, map] as const;
    }).pipe(
      Effect.flatMap((changed) =>
        Effect.forEach(changed, (id) => PubSub.publish(changes, id), { discard: true }),
      ),
    );

  const record = Effect.fn("ThreadThroughput.record")(function* (
    input: Parameters<ThreadThroughput["Service"]["record"]>[0],
  ) {
    if (!isMeasurableThroughput(input.outputTokens, input.durationMs)) return;
    const value: ThreadThroughputSample = {
      outputTokens: Math.round(input.outputTokens),
      durationMs: Math.round(input.durationMs),
      model: input.model.slice(0, 256),
      observedAt: DateTime.formatIso(yield* DateTime.now),
    };
    yield* update(input.threadId, (entry) =>
      // A response an earlier run or attempt finishes late does not describe the current one.
      entry.run !== null &&
      (isStale(entry) ||
        entry.run.runId !== input.runId ||
        (entry.run.attemptId !== null && entry.run.attemptId !== input.attemptId))
        ? entry
        : {
            ...entry,
            sample: {
              value,
              instance: input.providerInstanceId,
              runId: input.runId,
              attemptId: input.attemptId,
              // A run that has not named its attempt cannot vouch for the sample's model yet.
              selectedModel: entry.run?.attemptId == null ? null : entry.run.model,
            },
          },
    );
  });

  const runSelected = Effect.fn("ThreadThroughput.runSelected")(function* (
    threadId: ThreadId,
    run: RunSelection,
  ) {
    yield* update(threadId, (entry) => ({
      ...entry,
      run,
      // A switch before the run's first attempt began staled that attempt, not a later restart.
      stale:
        entry.stale !== null &&
        entry.stale.attemptId === null &&
        entry.stale.runId === run.runId &&
        run.attemptId !== null
          ? { runId: run.runId, attemptId: run.attemptId }
          : entry.stale,
      // A run started from the picker, so its model is the picker's until a change says otherwise.
      pickerModel: entry.pickerModel ?? run.model,
      sample: sampleFor(entry.sample, run),
    }));
  });

  const selectionChanged = Effect.fn("ThreadThroughput.selectionChanged")(function* (
    threadId: ThreadId,
    change: { readonly model: string; readonly providerSwitched: boolean },
  ) {
    // Compared with the picker's previous model, not the run's: the router or fallback can run
    // another model than the picker shows, and an effort change must not read as a model change.
    yield* update(threadId, (entry) => {
      const changed =
        change.providerSwitched ||
        (entry.pickerModel !== null && entry.pickerModel !== change.model);
      return {
        ...entry,
        pickerModel: change.model,
        stale:
          changed && entry.run !== null
            ? { runId: entry.run.runId, attemptId: entry.run.attemptId }
            : changed
              ? null
              : entry.stale,
        sample: changed ? null : entry.sample,
      };
    });
  });

  return ThreadThroughput.of({
    record,
    runSelected,
    selectionChanged,
    latest: Effect.fn("ThreadThroughput.latest")(function* (threadId: ThreadId) {
      return (yield* Ref.get(entries)).get(threadId)?.sample?.value ?? null;
    }),
    changes: Stream.fromPubSub(changes),
  });
});

export const layer = Layer.effect(ThreadThroughput, make);
