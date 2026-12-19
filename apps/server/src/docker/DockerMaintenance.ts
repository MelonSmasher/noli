import type {
  DockerCleanupRules,
  DockerProjectVolumesRemoval,
  DockerScheduleRemovalInput,
  ProjectId,
  ThreadId,
} from "@noli/contracts";
import * as Clock from "effect/Clock";
import * as Duration from "effect/Duration";
import * as Effect from "effect/Effect";
import * as Layer from "effect/Layer";
import * as Option from "effect/Option";
import * as PubSub from "effect/PubSub";
import * as Stream from "effect/Stream";

import * as ProjectStore from "../orchestration-v2/ProjectStore.ts";
import * as DockerInventory from "./DockerInventory.ts";
import * as DockerProxy from "./DockerProxy.ts";
import * as DockerResources from "./DockerResources.ts";

const DAY_MS = 24 * 60 * 60 * 1000;
/** Removals taken per pass; the rest follow in the next. */
const PASS_LIMIT = 100;
/** A pass waits at most this long for the engine to be listed. */
const ENGINE_WAIT = Duration.seconds(10);
/** While the engine a due removal is on doesn't answer, retry on this backoff. */
const RETRY_MIN = Duration.seconds(30);
const RETRY_MAX = Duration.minutes(30);
/** Containers first, so their networks and volumes are free; images last. */
const REMOVAL_ORDER = { container: 0, network: 1, volume: 2, image: 3, tag: 4 } as const;

export interface DockerRowChanges {
  readonly write: ReadonlyArray<DockerResources.DockerResourceRow>;
  readonly remove: ReadonlyArray<DockerResources.DockerRowChange>;
}

const keyOf = (row: DockerResources.DockerResourceRow): DockerResources.DockerRowChange => ({
  engineId: row.engineId,
  kind: row.kind,
  dockerId: row.dockerId,
});

const toProject = (row: DockerResources.DockerResourceRow, nowMs: number) => ({
  ...row,
  owner: { kind: "project", projectId: row.owner.projectId } as const,
  removeAfterMs: null,
  stoppedBy: null,
  updatedAtMs: nowMs,
});

/**
 * A deleted thread's rows under the rules resolved at deletion: what a rule removes waits out its
 * delay (0: right away) under the thread's own lane; kept, shared and anything a rule that is off
 * covers moves to the project; tag-only names are dropped. A removal already scheduled stays.
 */
export function planDockerThreadCleanup(
  threadId: ThreadId,
  rows: ReadonlyArray<DockerResources.DockerResourceRow>,
  rules: DockerCleanupRules,
  nowMs: number,
): DockerRowChanges {
  const write: Array<DockerResources.DockerResourceRow> = [];
  const remove: Array<DockerResources.DockerRowChange> = [];
  for (const row of rows) {
    if (row.owner.kind !== "thread" || row.owner.threadId !== threadId) continue;
    if (row.kind === "tag") {
      remove.push(keyOf(row));
      continue;
    }
    if (row.removeAfterMs !== null) continue;
    const days =
      row.keep !== null || (row.kind === "image" && row.shared)
        ? null
        : DockerProxy.dockerRemovalDelayDays(row.kind, rules);
    write.push(
      days === null
        ? toProject(row, nowMs)
        : { ...row, removeAfterMs: nowMs + days * DAY_MS, updatedAtMs: nowMs },
    );
  }
  return { write, remove };
}

/**
 * A removed project's rows, its threads' included: everything goes now except what was kept or
 * shared, and volumes but those the user agreed to remove (as its preview listed them, on that
 * engine); those rows are dropped, so what stays is yours.
 */
export function planDockerProjectRemoval(
  projectId: ProjectId,
  rows: ReadonlyArray<DockerResources.DockerResourceRow>,
  volumes: DockerProjectVolumesRemoval | null,
  nowMs: number,
): DockerRowChanges {
  const agreed = new Set(
    volumes?.volumes.map((volume) => `${volume.name}\u0000${volume.createdAtMs}`) ?? [],
  );
  const write: Array<DockerResources.DockerResourceRow> = [];
  const remove: Array<DockerResources.DockerRowChange> = [];
  for (const row of rows) {
    if (row.owner.projectId !== projectId) continue;
    const stays =
      row.kind === "tag" ||
      row.keep !== null ||
      (row.kind === "image" && row.shared) ||
      (row.kind === "volume" &&
        (row.engineId !== volumes?.engineId ||
          !agreed.has(`${row.dockerId}\u0000${row.createdAtMs}`)));
    if (stays) remove.push(keyOf(row));
    else write.push({ ...row, removeAfterMs: nowMs, updatedAtMs: nowMs });
  }
  return { write, remove };
}

/**
 * The delete prompt's Remove: each resource the preview listed is due now if it is still the same
 * one (a volume's `CreatedAt`), not kept, and the thread's or moved to its project.
 */
export function planDockerScheduledRemoval(
  input: DockerScheduleRemovalInput,
  rows: ReadonlyMap<string, DockerResources.DockerResourceRow>,
  nowMs: number,
): DockerRowChanges {
  const write: Array<DockerResources.DockerResourceRow> = [];
  for (const key of input.resources) {
    const row = rows.get(DockerResources.dockerRowKey(key.kind, key.id));
    if (
      row === undefined ||
      row.engineId !== input.engineId ||
      row.keep !== null ||
      (row.kind === "volume" && row.createdAtMs !== key.createdAtMs) ||
      row.owner.projectId !== input.projectId ||
      (row.owner.kind === "thread" && row.owner.threadId !== input.threadId)
    ) {
      continue;
    }
    write.push({ ...row, removeAfterMs: nowMs, updatedAtMs: nowMs });
  }
  return { write, remove: [] };
}

/** Due removals in the order they can succeed: containers, networks, volumes, images. */
export function orderDockerRemovals(
  rows: ReadonlyArray<DockerResources.DockerResourceRow>,
): ReadonlyArray<ReadonlyArray<DockerResources.DockerResourceRow>> {
  const groups: Array<Array<DockerResources.DockerResourceRow>> = [[], [], [], [], []];
  for (const row of rows) groups[REMOVAL_ORDER[row.kind]]!.push(row);
  return groups.filter((group) => group.length > 0);
}

/**
 * Every row change may schedule or cancel a removal; a burst wakes the loop once. `takeAll` alone:
 * after a `take` it would wait for a second change.
 */
export const dockerRowsChanged = (
  changes: PubSub.Subscription<DockerResources.DockerRowChange>,
): Effect.Effect<void> => PubSub.takeAll(changes).pipe(Effect.asVoid);

/**
 * One timer, armed for the earliest pending removal and none while nothing waits. Each due item is
 * rechecked before it is removed; what can't be removed (in use, kept, other tags) moves to the
 * project, or stays yours when its project is gone.
 */
export const layer = Layer.effectDiscard(
  Effect.gen(function* () {
    const resources = yield* DockerResources.DockerResources;
    const proxy = yield* DockerProxy.DockerProxy;
    const inventory = yield* DockerInventory.DockerInventory;
    const projects = yield* ProjectStore.ProjectStoreV2;
    const changes = yield* resources.subscribeChanges;
    const changed = dockerRowsChanged(changes);

    const settle = Effect.fnUntraced(function* (
      row: DockerResources.DockerResourceRow,
      outcome: DockerProxy.DockerRemovalOutcome,
      nowMs: number,
    ) {
      switch (outcome.kind) {
        case "removed":
        case "gone":
          return yield* resources.remove(row.engineId, [keyOf(row)]);
        case "kept": {
          yield* Effect.logInfo("A Docker resource due for removal stays.", {
            kind: row.kind,
            reason: outcome.reason,
          });
          const project = yield* projects
            .get(row.owner.projectId)
            .pipe(Effect.orElseSucceed(() => Option.none()));
          return yield* Option.isNone(project)
            ? resources.remove(row.engineId, [keyOf(row)])
            : resources.apply({ write: [toProject(row, nowMs)], remove: [] });
        }
        case "skipped":
        case "unavailable":
          return;
      }
    });

    /**
     * Takes the connected engine's due items; rows of another engine wait for it to connect.
     * Answers that engine (null when none answers) and whether any item is still due after it:
     * its engine isn't answering, or it failed. The loop then backs off instead of retrying.
     */
    const pass = Effect.fn("DockerMaintenance.pass")(function* (nowMs: number) {
      yield* inventory.acquire;
      const ready = yield* inventory.ready.pipe(Effect.timeoutOption(ENGINE_WAIT));
      const status = Option.isSome(ready) ? ready.value.state.engine : null;
      if (status?.status !== "connected") return { engineId: null, stuck: true };
      const engineId: string = status.engine.id;
      const due = yield* resources.dueRows(engineId, nowMs, PASS_LIMIT);
      let stuck = false;
      for (const group of orderDockerRemovals(due)) {
        yield* Effect.forEach(
          group,
          (row) =>
            proxy.removeRecorded(row, nowMs).pipe(
              Effect.catchTags({
                DockerEngineUnavailable: () => Effect.succeed({ kind: "unavailable" } as const),
              }),
              Effect.tap((outcome) =>
                Effect.sync(() => {
                  if (outcome.kind === "unavailable" || outcome.kind === "skipped") stuck = true;
                }),
              ),
              Effect.flatMap((outcome) => settle(row, outcome, nowMs)),
              Effect.catchCause((cause) =>
                Effect.logWarning("Could not remove a Docker resource.", cause).pipe(
                  Effect.andThen(
                    Effect.sync(() => {
                      stuck = true;
                    }),
                  ),
                ),
              ),
            ),
          // Containers wait out Docker's stop timeout; a few at once.
          { concurrency: group[0]?.kind === "container" ? 4 : 1, discard: true },
        );
      }
      return { engineId, stuck };
    }, Effect.scoped);

    /**
     * Answers when an engine other than `engineId` is connected, or a new connection after none
     * answered (then the state at the time of asking doesn't count): its due rows can go now.
     */
    const engineChanged = (engineId: string | null) =>
      inventory.changes.pipe(
        Stream.map((state) =>
          state.engine?.status === "connected" ? state.engine.engine.id : null,
        ),
        Stream.changes,
        Stream.drop(engineId === null ? 1 : 0),
        Stream.filter((id) => id !== null && id !== engineId),
        Stream.runHead,
      );

    // A project removed while this server couldn't clean up after it (the CLI with no server
    // running, a crash right after the removal) still owns rows: they go as its removal would.
    const removedProjects = Effect.gen(function* () {
      const nowMs = yield* Clock.currentTimeMillis;
      for (const projectId of yield* resources.projectIds) {
        const removed = yield* projects.get(projectId).pipe(
          Effect.map(Option.isNone),
          Effect.orElseSucceed(() => false),
        );
        if (!removed) continue;
        // Removals already scheduled (by the removal itself, or a thread's deletion) stand.
        const rows = (yield* resources.projectRows(projectId)).filter(
          (row) => row.removeAfterMs === null,
        );
        yield* resources.apply(planDockerProjectRemoval(projectId, rows, null, nowMs));
      }
    }).pipe(
      Effect.catchCause((cause) =>
        Effect.logWarning("Could not clean up after removed projects' Docker resources.", cause),
      ),
    );

    yield* Effect.gen(function* () {
      yield* removedProjects;
      let retry = RETRY_MIN;
      // The engine the last pass reached: only its removals arm the timer.
      let engineId: string | null = null;
      for (;;) {
        const next = yield* resources
          .nextRemovalAt(engineId)
          .pipe(Effect.orElseSucceed(() => null));
        const nowMs = yield* Clock.currentTimeMillis;
        const woken = Effect.raceFirst(
          changed,
          engineChanged(engineId).pipe(
            Effect.andThen(
              Effect.sync(() => {
                engineId = null;
              }),
            ),
          ),
        );
        if (next === null) {
          yield* woken;
          continue;
        }
        if (next > nowMs) {
          yield* Effect.raceFirst(Effect.sleep(Duration.millis(next - nowMs)), woken);
          continue;
        }
        const result = yield* pass(nowMs).pipe(
          Effect.orElseSucceed(() => ({ engineId, stuck: true })),
        );
        engineId = result.engineId;
        if (!result.stuck) {
          retry = RETRY_MIN;
          continue;
        }
        // A failing engine keeps its backoff; another engine connecting has its own work.
        yield* engineChanged(engineId).pipe(
          Effect.asVoid,
          Effect.timeoutOrElse({ duration: retry, orElse: () => Effect.void }),
        );
        retry = Duration.min(Duration.times(retry, 2), RETRY_MAX);
      }
    }).pipe(Effect.forkScoped);
  }),
);
