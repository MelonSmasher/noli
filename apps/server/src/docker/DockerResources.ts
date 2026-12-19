import type { ProjectId, ThreadId } from "@noli/contracts";
import * as NodeSqliteClient from "@noli/shared/nodeSqliteClient";
import * as Clock from "effect/Clock";
import * as Context from "effect/Context";
import * as Effect from "effect/Effect";
import * as Layer from "effect/Layer";
import * as PubSub from "effect/PubSub";
import * as Semaphore from "effect/Semaphore";
import type * as Scope from "effect/Scope";
import * as SqlClient from "effect/sql/SqlClient";

import { PersistenceSqlError } from "../persistence/Errors.ts";

/** `tag`: a thread's name on an image that isn't its own, which it may move but never remove. */
export type DockerRowKind = "container" | "image" | "volume" | "network" | "tag";

export type DockerRowOwner =
  | { readonly kind: "thread"; readonly threadId: ThreadId; readonly projectId: ProjectId }
  | { readonly kind: "project"; readonly projectId: ProjectId };

/** One `docker_resources` row: the record that a thread made, built, pulled or adopted it. */
export interface DockerResourceRow {
  readonly engineId: string;
  readonly kind: DockerRowKind;
  /** The full Docker ID; a volume's name; for a tag-only row `<image ID> <name>`. */
  readonly dockerId: string;
  /** For a volume, Docker's `CreatedAt`, which completes its identity. */
  readonly createdAtMs: number;
  readonly owner: DockerRowOwner;
  readonly origin: "agent" | "terminal";
  readonly adopted: boolean;
  /** Another thread pulled or built the same image; no rule or Prune removes it. */
  readonly shared: boolean;
  /** Who pinned it; only that side may release an agent's pin. */
  readonly keep: "user" | "agent" | null;
  readonly stoppedBy: "archive" | null;
  readonly removeAfterMs: number | null;
  /** Images: the tags the thread's own build, pull or `tag` put on it. */
  readonly tags: ReadonlyArray<string>;
  /** A container Docker may restart on its own whose bind sources are checked on every start. */
  readonly startChecked: boolean;
  /** The directories its bind mounts were allowed under at create. */
  readonly bindRoots: ReadonlyArray<string>;
  readonly updatedAtMs: number;
}

export type DockerRowPatch = Partial<
  Pick<
    DockerResourceRow,
    | "owner"
    | "adopted"
    | "shared"
    | "keep"
    | "stoppedBy"
    | "removeAfterMs"
    | "tags"
    | "startChecked"
    | "bindRoots"
  >
>;

export const dockerRowKey = (kind: DockerRowKind, dockerId: string) => `${kind}:${dockerId}`;
export const dockerTagRowId = (imageId: string, name: string) => `${imageId} ${name}`;
export const parseDockerTagRowId = (dockerId: string) => {
  const space = dockerId.indexOf(" ");
  return { imageId: dockerId.slice(0, space), name: dockerId.slice(space + 1) };
};

export interface DockerRowChange {
  readonly engineId: string;
  readonly kind: DockerRowKind;
  readonly dockerId: string;
}

export class DockerResources extends Context.Service<
  DockerResources,
  {
    /**
     * The engine's rows, read once and then kept in step with every write: read it synchronously,
     * since it changes as rows are written.
     */
    readonly rows: (engineId: string) => Effect.Effect<ReadonlyMap<string, DockerResourceRow>>;
    /** Writes the row whole; nothing is written when it is unchanged. */
    readonly record: (row: DockerResourceRow) => Effect.Effect<void, PersistenceSqlError>;
    /** Changes the fields given on an existing row; nothing is written when none differs. */
    readonly update: (
      engineId: string,
      kind: DockerRowKind,
      dockerId: string,
      patch: DockerRowPatch,
    ) => Effect.Effect<void, PersistenceSqlError>;
    readonly remove: (
      engineId: string,
      keys: ReadonlyArray<{ readonly kind: DockerRowKind; readonly dockerId: string }>,
    ) => Effect.Effect<void, PersistenceSqlError>;
    /** Every row change from now on, so the inventory can classify the resource again. */
    readonly subscribeChanges: Effect.Effect<
      PubSub.Subscription<DockerRowChange>,
      never,
      Scope.Scope
    >;
    /** Any engine has a row whose starts must be checked, so the watcher has to run. */
    readonly anyStartChecked: Effect.Effect<boolean, PersistenceSqlError>;
    /**
     * Runs `effect` holding each key's turn on the engine, taken in the order given. Every
     * operation that moves or removes an image name takes that name's turn (`name:<ref>`), and an
     * image's (`image:<id>`) first when it names one, so no two of them race on a name.
     */
    readonly withTurns: <A, E, R>(
      engineId: string,
      keys: ReadonlyArray<string>,
      effect: Effect.Effect<A, E, R>,
    ) => Effect.Effect<A, E, R>;
    /** Marks pulls in flight for these names, so a tag put on one from outside is noticed. */
    readonly watchNames: (
      engineId: string,
      names: ReadonlyArray<string>,
    ) => Effect.Effect<{ readonly taggedOutside: () => boolean; readonly release: () => void }>;
    /** The watcher saw `name` tagged; a pull watching it must not claim it. */
    readonly sawTag: (engineId: string, name: string) => void;
  }
>()("noli/docker/DockerResources") {}

interface DbRow {
  readonly engine_id: string;
  readonly kind: DockerRowKind;
  readonly docker_id: string;
  readonly created_at: number;
  readonly owner_kind: "thread" | "project";
  readonly thread_id: string | null;
  readonly project_id: string;
  readonly origin: "agent" | "terminal";
  readonly adopted: number;
  readonly shared: number;
  readonly keep: "user" | "agent" | null;
  readonly stopped_by: "archive" | null;
  readonly remove_after: number | null;
  readonly tags: string;
  readonly start_checked: number;
  readonly bind_roots: string;
  readonly updated_at: number;
}

const stringArray = (json: string): ReadonlyArray<string> => {
  try {
    const value: unknown = JSON.parse(json);
    return Array.isArray(value) ? value.filter((item) => typeof item === "string") : [];
  } catch {
    return [];
  }
};

const fromDb = (row: DbRow): DockerResourceRow => ({
  engineId: row.engine_id,
  kind: row.kind,
  dockerId: row.docker_id,
  createdAtMs: Number(row.created_at),
  owner:
    row.owner_kind === "thread" && row.thread_id !== null
      ? {
          kind: "thread",
          threadId: row.thread_id as ThreadId,
          projectId: row.project_id as ProjectId,
        }
      : { kind: "project", projectId: row.project_id as ProjectId },
  origin: row.origin,
  adopted: Number(row.adopted) === 1,
  shared: Number(row.shared) === 1,
  keep: row.keep,
  stoppedBy: row.stopped_by,
  removeAfterMs: row.remove_after === null ? null : Number(row.remove_after),
  tags: stringArray(row.tags),
  startChecked: Number(row.start_checked) === 1,
  bindRoots: stringArray(row.bind_roots),
  updatedAtMs: Number(row.updated_at),
});

/** The fields a write carries; `updatedAtMs` alone never makes a row different. */
const sameRow = (left: DockerResourceRow, right: DockerResourceRow) =>
  JSON.stringify({ ...left, updatedAtMs: 0 }) === JSON.stringify({ ...right, updatedAtMs: 0 });

const make = Effect.gen(function* () {
  const sql = yield* SqlClient.SqlClient;
  const changes = yield* PubSub.unbounded<DockerRowChange>();
  const mirrors = new Map<string, Map<string, DockerResourceRow>>();
  const loading = yield* Semaphore.make(1);

  const sqlError = (operation: string) => (cause: unknown) =>
    new PersistenceSqlError({ operation, cause });

  const rows = Effect.fn("DockerResources.rows")(function* (engineId: string) {
    const loaded = mirrors.get(engineId);
    if (loaded !== undefined) return loaded as ReadonlyMap<string, DockerResourceRow>;
    return yield* loading.withPermit(
      Effect.gen(function* () {
        const again = mirrors.get(engineId);
        if (again !== undefined) return again as ReadonlyMap<string, DockerResourceRow>;
        const found = yield* sql<DbRow>`
          SELECT * FROM docker_resources WHERE engine_id = ${engineId}
        `.pipe(
          NodeSqliteClient.readOnly,
          // Unreadable rows leave everything Yours, the safe side, until the next read.
          Effect.catch((cause) =>
            Effect.logWarning("Could not read Docker ownership rows.", cause).pipe(Effect.as(null)),
          ),
        );
        if (found === null) return new Map<string, DockerResourceRow>();
        const mirror = new Map(
          found.map(fromDb).map((row) => [dockerRowKey(row.kind, row.dockerId), row] as const),
        );
        mirrors.set(engineId, mirror);
        return mirror as ReadonlyMap<string, DockerResourceRow>;
      }),
    );
  });

  const publish = (change: DockerRowChange) => PubSub.publish(changes, change);

  const write = (row: DockerResourceRow) => sql`
    INSERT INTO docker_resources (
      engine_id, kind, docker_id, created_at, owner_kind, thread_id, project_id, origin,
      adopted, shared, keep, stopped_by, remove_after, tags, start_checked, bind_roots, updated_at
    ) VALUES (
      ${row.engineId}, ${row.kind}, ${row.dockerId}, ${row.createdAtMs}, ${row.owner.kind},
      ${row.owner.kind === "thread" ? row.owner.threadId : null}, ${row.owner.projectId},
      ${row.origin}, ${row.adopted ? 1 : 0}, ${row.shared ? 1 : 0}, ${row.keep},
      ${row.stoppedBy}, ${row.removeAfterMs}, ${JSON.stringify(row.tags)},
      ${row.startChecked ? 1 : 0}, ${JSON.stringify(row.bindRoots)}, ${row.updatedAtMs}
    )
    ON CONFLICT (engine_id, kind, docker_id) DO UPDATE SET
      created_at = excluded.created_at,
      owner_kind = excluded.owner_kind,
      thread_id = excluded.thread_id,
      project_id = excluded.project_id,
      origin = excluded.origin,
      adopted = excluded.adopted,
      shared = excluded.shared,
      keep = excluded.keep,
      stopped_by = excluded.stopped_by,
      remove_after = excluded.remove_after,
      tags = excluded.tags,
      start_checked = excluded.start_checked,
      bind_roots = excluded.bind_roots,
      updated_at = excluded.updated_at
  `;

  const record = Effect.fn("DockerResources.record")(function* (row: DockerResourceRow) {
    const mirror = (yield* rows(row.engineId)) as Map<string, DockerResourceRow>;
    const key = dockerRowKey(row.kind, row.dockerId);
    const existing = mirror.get(key);
    if (existing !== undefined && sameRow(existing, row)) return;
    yield* write(row).pipe(Effect.mapError(sqlError("recordDockerResource")));
    mirror.set(key, row);
    yield* publish({ engineId: row.engineId, kind: row.kind, dockerId: row.dockerId });
  });

  const update = Effect.fn("DockerResources.update")(function* (
    engineId: string,
    kind: DockerRowKind,
    dockerId: string,
    patch: DockerRowPatch,
  ) {
    const mirror = yield* rows(engineId);
    const existing = mirror.get(dockerRowKey(kind, dockerId));
    if (existing === undefined) return;
    yield* record({ ...existing, ...patch, updatedAtMs: yield* Clock.currentTimeMillis });
  });

  const remove = Effect.fn("DockerResources.remove")(function* (
    engineId: string,
    keys: ReadonlyArray<{ readonly kind: DockerRowKind; readonly dockerId: string }>,
  ) {
    const mirror = (yield* rows(engineId)) as Map<string, DockerResourceRow>;
    const present = keys.filter(({ kind, dockerId }) => mirror.has(dockerRowKey(kind, dockerId)));
    if (present.length === 0) return;
    yield* sql
      .withTransaction(
        Effect.forEach(
          present,
          ({ kind, dockerId }) => sql`
            DELETE FROM docker_resources
            WHERE engine_id = ${engineId} AND kind = ${kind} AND docker_id = ${dockerId}
          `,
          { discard: true },
        ),
      )
      .pipe(Effect.mapError(sqlError("removeDockerResources")));
    for (const { kind, dockerId } of present) {
      mirror.delete(dockerRowKey(kind, dockerId));
      yield* publish({ engineId, kind, dockerId });
    }
  });

  const anyStartChecked = sql<{ readonly found: number }>`
    SELECT 1 AS found FROM docker_resources WHERE start_checked = 1 LIMIT 1
  `.pipe(
    NodeSqliteClient.readOnly,
    Effect.map((found) => found.length > 0),
    Effect.mapError(sqlError("findStartCheckedDockerResources")),
    Effect.withSpan("DockerResources.anyStartChecked"),
  );

  // One semaphore per key while anyone holds or waits for it, so idle keys cost nothing.
  const turns = new Map<string, { readonly semaphore: Semaphore.Semaphore; users: number }>();
  const withTurn = <A, E, R>(key: string, effect: Effect.Effect<A, E, R>): Effect.Effect<A, E, R> =>
    Effect.acquireUseRelease(
      Effect.sync(() => {
        const turn = turns.get(key) ?? { semaphore: Semaphore.makeUnsafe(1), users: 0 };
        turn.users += 1;
        turns.set(key, turn);
        return turn;
      }),
      (turn) => turn.semaphore.withPermit(effect),
      (turn) =>
        Effect.sync(() => {
          turn.users -= 1;
          if (turn.users === 0) turns.delete(key);
        }),
    );
  const withTurns = <A, E, R>(
    engineId: string,
    keys: ReadonlyArray<string>,
    effect: Effect.Effect<A, E, R>,
  ): Effect.Effect<A, E, R> =>
    [...new Set(keys)].reduceRight<Effect.Effect<A, E, R>>(
      (inner, key) => withTurn(`${engineId}\u0000${key}`, inner),
      effect,
    );

  const watched = new Map<string, Set<{ tagged: boolean }>>();
  const watchNames = (engineId: string, names: ReadonlyArray<string>) =>
    Effect.sync(() => {
      const mark = { tagged: false };
      const keys = names.map((name) => `${engineId}\u0000${name}`);
      for (const key of keys) {
        const marks = watched.get(key) ?? new Set();
        marks.add(mark);
        watched.set(key, marks);
      }
      return {
        taggedOutside: () => mark.tagged,
        release: () => {
          for (const key of keys) {
            const marks = watched.get(key);
            marks?.delete(mark);
            if (marks?.size === 0) watched.delete(key);
          }
        },
      };
    });
  const sawTag = (engineId: string, name: string) => {
    for (const mark of watched.get(`${engineId}\u0000${name}`) ?? []) mark.tagged = true;
  };

  return DockerResources.of({
    rows,
    record,
    update,
    remove,
    subscribeChanges: PubSub.subscribe(changes),
    anyStartChecked,
    withTurns,
    watchNames,
    sawTag,
  });
});

export const layer = Layer.effect(DockerResources, make);
