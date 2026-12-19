import type { DockerCleanupRules, ProjectId, ThreadId } from "@noli/contracts";
import * as Clock from "effect/Clock";
import * as Duration from "effect/Duration";
import * as Effect from "effect/Effect";
import * as Layer from "effect/Layer";
import * as Option from "effect/Option";
import * as PubSub from "effect/PubSub";

import * as ProjectStore from "../orchestration-v2/ProjectStore.ts";
import * as DockerProxy from "./DockerProxy.ts";
import * as DockerResources from "./DockerResources.ts";

const DAY_MS = 24 * 60 * 60 * 1000;
/** Removals taken per pass; the rest follow in the next. */
const PASS_LIMIT = 100;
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
 * shared, and volumes unless asked for; those rows are dropped, so what stays is yours.
 */
export function planDockerProjectRemoval(
  projectId: ProjectId,
  rows: ReadonlyArray<DockerResources.DockerResourceRow>,
  volumes: boolean,
  nowMs: number,
): DockerRowChanges {
  const write: Array<DockerResources.DockerResourceRow> = [];
  const remove: Array<DockerResources.DockerRowChange> = [];
  for (const row of rows) {
    if (row.owner.projectId !== projectId) continue;
    const stays =
      row.kind === "tag" ||
      row.keep !== null ||
      (row.kind === "image" && row.shared) ||
      (row.kind === "volume" && !volumes);
    if (stays) remove.push(keyOf(row));
    else write.push({ ...row, removeAfterMs: nowMs, updatedAtMs: nowMs });
  }
  return { write, remove };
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
 * One timer, armed for the earliest pending removal and none while nothing waits. Each due item is
 * rechecked before it is removed; what can't be removed (in use, kept, other tags) moves to the
 * project, or stays yours when its project is gone.
 */
export const layer = Layer.effectDiscard(
  Effect.gen(function* () {
    const resources = yield* DockerResources.DockerResources;
    const proxy = yield* DockerProxy.DockerProxy;
    const projects = yield* ProjectStore.ProjectStoreV2;
    const changes = yield* resources.subscribeChanges;
    // Every row change may schedule or cancel a removal; a burst wakes the loop once.
    const changed = PubSub.take(changes).pipe(
      Effect.andThen(PubSub.takeAll(changes)),
      Effect.asVoid,
    );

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
     * Answers whether any due item is still due after it: its engine isn't answering, or it
     * failed. The loop then backs off instead of taking it again at once.
     */
    const pass = Effect.fn("DockerMaintenance.pass")(function* (nowMs: number) {
      const due = yield* resources.dueRows(nowMs, PASS_LIMIT);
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
      return stuck;
    });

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
        yield* resources.apply(planDockerProjectRemoval(projectId, rows, false, nowMs));
      }
    }).pipe(
      Effect.catchCause((cause) =>
        Effect.logWarning("Could not clean up after removed projects' Docker resources.", cause),
      ),
    );

    yield* Effect.gen(function* () {
      yield* removedProjects;
      let retry = RETRY_MIN;
      for (;;) {
        const next = yield* resources.nextRemovalAt.pipe(Effect.orElseSucceed(() => null));
        const nowMs = yield* Clock.currentTimeMillis;
        if (next === null) {
          yield* changed;
          continue;
        }
        if (next > nowMs) {
          yield* Effect.raceFirst(Effect.sleep(Duration.millis(next - nowMs)), changed);
          continue;
        }
        const stuck = yield* pass(nowMs).pipe(Effect.orElseSucceed(() => true));
        if (!stuck) {
          retry = RETRY_MIN;
          continue;
        }
        yield* Effect.sleep(retry);
        retry = Duration.min(Duration.times(retry, 2), RETRY_MAX);
      }
    }).pipe(Effect.forkScoped);
  }),
);
