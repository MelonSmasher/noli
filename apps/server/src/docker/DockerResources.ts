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
  /**
   * Images from the classic builder: the untagged parents its build made (not cache hits), child
   * first. Docker hides them while the image exists and keeps them after it, so they go with it.
   */
  readonly intermediates: ReadonlyArray<string>;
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
    | "intermediates"
  >
>;

export const dockerRowKey = (kind: DockerRowKind, dockerId: string) => `${kind}:${dockerId}`;
export const dockerTagRowId = (imageId: string, name: string) => `${imageId} ${name}`;
export const parseDockerTagRowId = (dockerId: string) => {
  const space = dockerId.indexOf(" ");
  return { imageId: dockerId.slice(0, space), name: dockerId.slice(space + 1) };
};

/** Kinds of yours a thread can be given access to; images of yours stay read-only. */
export type DockerAccessKind = "container" | "volume" | "network";

/** One `docker_access` row: a thread may use this resource of yours (§1 Access to yours). */
export interface DockerAccessRow {
  readonly engineId: string;
  /** Null on a check-only row: a rebuilt service whose access ended, still checked on starts. */
  readonly threadId: ThreadId | null;
  readonly kind: DockerAccessKind;
  readonly dockerId: string;
  /** Docker's creation time; a volume's identity is its name plus this. */
  readonly createdAtMs: number;
  readonly grantedAtMs: number;
  readonly startChecked: boolean;
  readonly bindRoots: ReadonlyArray<string>;
  /** A rebuilt service: the container it replaced. */
  readonly replacementOf: string | null;
}

export type DockerAccessPatch = Partial<
  Pick<DockerAccessRow, "startChecked" | "bindRoots" | "createdAtMs">
>;

/** Every row on one resource, by thread (`""` for the check-only row). */
export type DockerAccessRows = ReadonlyMap<string, ReadonlyMap<string, DockerAccessRow>>;

export const dockerAccessThreadKey = (threadId: ThreadId | null) => threadId ?? "";

export interface DockerRowChange {
  readonly engineId: string;
  readonly kind: DockerRowKind;
  readonly dockerId: string;
}

/** Where a volume helper mounts its one volume, read-only. */
export const DOCKER_HELPER_MOUNT = "/v";

/** One `docker_helpers` row: a container Noli made, never started, to read one volume through. */
export interface DockerHelperRow {
  readonly engineId: string;
  readonly name: string;
  readonly volumeName: string;
  readonly volumeCreatedAtMs: number;
  /** Null until Docker answers the create. */
  readonly containerId: string | null;
  readonly createdAtMs: number;
}

/** An engine's helpers by name and the empty image they are made from, live like `rows`. */
export interface DockerHelpers {
  readonly rows: ReadonlyMap<string, DockerHelperRow>;
  readonly ids: ReadonlySet<string>;
  readonly imageId: string | null;
}

const jsonRecord = (value: unknown): Record<string, unknown> =>
  typeof value === "object" && value !== null ? (value as Record<string, unknown>) : {};
const jsonText = (value: unknown): string => (typeof value === "string" ? value : "");

/**
 * A helper as Noli makes it, from a container list item or an inspect: created and never started,
 * made from the empty image, with one read-only mount of `volumeName` at the fixed path and no
 * network. A failed start leaves it `created`, so an inspect also needs an unset `StartedAt`.
 */
export function hasDockerHelperShape(
  value: unknown,
  volumeName: string,
  imageId: string | null,
): boolean {
  const json = jsonRecord(value);
  if (imageId === null || (jsonText(json.ImageID) || jsonText(json.Image)) !== imageId) {
    return false;
  }
  const state = json.State;
  if (typeof state === "string") {
    if (state !== "created") return false;
  } else {
    const startedAt = jsonText(jsonRecord(state).StartedAt);
    if (jsonText(jsonRecord(state).Status) !== "created") return false;
    if (startedAt !== "" && !startedAt.startsWith("0001-01-01")) return false;
    if (jsonRecord(json.Config).NetworkDisabled !== true) return false;
  }
  if (jsonText(jsonRecord(json.HostConfig).NetworkMode) !== "none") return false;
  const mounts = Array.isArray(json.Mounts) ? json.Mounts.map(jsonRecord) : [];
  const [mount] = mounts;
  return (
    mounts.length === 1 &&
    mount !== undefined &&
    mount.Type === "volume" &&
    mount.Name === volumeName &&
    mount.Destination === DOCKER_HELPER_MOUNT &&
    mount.RW === false
  );
}

/**
 * Hidden from every view: a container whose ID a helper row holds, or, for a row whose create
 * has not answered yet, the container of that name with a helper's shape. No label hides anything.
 */
export function isDockerHelperContainer(helpers: DockerHelpers, value: unknown): boolean {
  const json = jsonRecord(value);
  if (helpers.ids.has(jsonText(json.Id))) return true;
  const name = (Array.isArray(json.Names) ? jsonText(json.Names[0]) : jsonText(json.Name)).replace(
    /^\//,
    "",
  );
  const row = helpers.rows.get(name);
  return (
    row !== undefined &&
    row.containerId === null &&
    hasDockerHelperShape(json, row.volumeName, helpers.imageId)
  );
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
    /** With `createdAtMs`, a row goes only while it records that creation, not a replacement's. */
    readonly remove: (
      engineId: string,
      keys: ReadonlyArray<{
        readonly kind: DockerRowKind;
        readonly dockerId: string;
        readonly createdAtMs?: number;
      }>,
    ) => Effect.Effect<void, PersistenceSqlError>;
    /** Every row change from now on, so the inventory can classify the resource again. */
    readonly subscribeChanges: Effect.Effect<
      PubSub.Subscription<DockerRowChange>,
      never,
      Scope.Scope
    >;
    /** The engine's access rows by resource key (`kind:id`), live like `rows`; fails unread. */
    readonly access: (engineId: string) => Effect.Effect<DockerAccessRows, PersistenceSqlError>;
    /** `grantAccessNow` that waits for its write: live in the mirror even if the write fails. */
    readonly grantAccess: (
      rows: ReadonlyArray<DockerAccessRow>,
    ) => Effect.Effect<void, PersistenceSqlError>;
    /**
     * Patches a grant's metadata, mirror first, only while `grant` (as the caller read it) is
     * still the live row: one ended or granted again since is left as it is, never brought back.
     */
    readonly updateAccess: (
      grant: DockerAccessRow,
      patch: DockerAccessPatch,
    ) => Effect.Effect<void, PersistenceSqlError>;
    /**
     * Grants with the mirror first: the rows are live once this returns, and the effect it
     * answers persists them. Takes no I/O, so it can run under a caller's lock.
     */
    readonly grantAccessNow: (
      rows: ReadonlyArray<DockerAccessRow>,
    ) => Effect.Effect<Effect.Effect<void, PersistenceSqlError>>;
    /** Deletes access rows; with no `threadId` given, every row on that resource. */
    readonly removeAccess: (
      engineId: string,
      keys: ReadonlyArray<{
        readonly kind: DockerAccessKind;
        readonly dockerId: string;
        readonly threadId?: ThreadId | null;
      }>,
    ) => Effect.Effect<void, PersistenceSqlError>;
    /**
     * Ends a thread's access, on every engine or to the resources named: its rows go, except a
     * rebuilt service's, which stays as a check-only row. Answers the rows it ended.
     */
    readonly endAccess: (
      threadId: ThreadId,
      keys?: ReadonlyArray<{
        readonly engineId: string;
        readonly kind: DockerAccessKind;
        readonly dockerId: string;
      }>,
    ) => Effect.Effect<ReadonlyArray<DockerAccessRow>, PersistenceSqlError>;
    /**
     * `endAccess` of these rows read from the mirror, mirror first: they are gone once this
     * returns, and the effect it answers persists that. Takes no I/O, so it can run under a lock.
     */
    readonly endAccessNow: (
      threadId: ThreadId,
      rows: ReadonlyArray<DockerAccessRow>,
    ) => Effect.Effect<Effect.Effect<void, PersistenceSqlError>>;
    /** The thread's ended rows whose delete hasn't reached the database yet. */
    readonly unsavedAccessEnds: (
      threadId: ThreadId,
    ) => Effect.Effect<ReadonlyArray<DockerAccessRow>>;
    /** Writes every access change an earlier failed write left pending; nothing when none is. */
    readonly flushAccess: Effect.Effect<void, PersistenceSqlError>;
    /** A thread's rows on every engine, read from the database. */
    readonly threadRows: (
      threadId: ThreadId,
    ) => Effect.Effect<ReadonlyArray<DockerResourceRow>, PersistenceSqlError>;
    /** A project's rows on every engine, its threads' included. */
    readonly projectRows: (
      projectId: ProjectId,
    ) => Effect.Effect<ReadonlyArray<DockerResourceRow>, PersistenceSqlError>;
    /** Every project that owns a row, itself or through a thread, on any engine. */
    readonly projectIds: Effect.Effect<ReadonlyArray<ProjectId>, PersistenceSqlError>;
    /** The earliest pending removal on that engine (null: any), or null when nothing waits. */
    readonly nextRemovalAt: (
      engineId: string | null,
    ) => Effect.Effect<number | null, PersistenceSqlError>;
    /**
     * The engine's rows whose removal is due, at most `limit`, in removal order (containers,
     * networks, volumes, images; oldest first within a kind), so a batch never takes a volume
     * before the container using it.
     */
    readonly dueRows: (
      engineId: string,
      nowMs: number,
      limit: number,
    ) => Effect.Effect<ReadonlyArray<DockerResourceRow>, PersistenceSqlError>;
    /** Writes and deletes rows on any engines in one transaction; unchanged writes are skipped. */
    readonly apply: (input: {
      readonly write: ReadonlyArray<DockerResourceRow>;
      readonly remove: ReadonlyArray<DockerRowChange>;
    }) => Effect.Effect<void, PersistenceSqlError>;
    /** Any engine has a row or unsaved grant whose starts must be checked, so the watcher runs. */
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
    /** The engine's volume helpers and helper image, read once and kept in step with writes. */
    readonly helpers: (engineId: string) => Effect.Effect<DockerHelpers>;
    readonly recordHelper: (row: DockerHelperRow) => Effect.Effect<void, PersistenceSqlError>;
    readonly setHelperContainer: (
      engineId: string,
      name: string,
      containerId: string,
    ) => Effect.Effect<void, PersistenceSqlError>;
    /** Once Docker confirms the container removed, or reconcile finds it isn't a helper. */
    readonly removeHelper: (
      engineId: string,
      name: string,
    ) => Effect.Effect<void, PersistenceSqlError>;
    readonly setHelperImage: (
      engineId: string,
      imageId: string,
    ) => Effect.Effect<void, PersistenceSqlError>;
    /** A container or image just became a known helper's; a view listing it must drop it. */
    readonly subscribeHelperChanges: Effect.Effect<
      PubSub.Subscription<DockerRowChange>,
      never,
      Scope.Scope
    >;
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
  readonly intermediates: string;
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
  intermediates: stringArray(row.intermediates),
  updatedAtMs: Number(row.updated_at),
});

/**
 * The same resource under the same terms: identity, owner, Keep, shared, tags and any scheduled
 * removal. A cleanup plan skips an item for which this no longer holds.
 */
export const sameRecord = (left: DockerResourceRow, right: DockerResourceRow) =>
  left.createdAtMs === right.createdAtMs &&
  left.owner.kind === right.owner.kind &&
  left.owner.projectId === right.owner.projectId &&
  (left.owner.kind === "thread" ? left.owner.threadId : null) ===
    (right.owner.kind === "thread" ? right.owner.threadId : null) &&
  left.keep === right.keep &&
  left.shared === right.shared &&
  left.adopted === right.adopted &&
  left.removeAfterMs === right.removeAfterMs &&
  JSON.stringify(left.tags) === JSON.stringify(right.tags);

/** The fields a write carries; `updatedAtMs` alone never makes a row different. */
const sameRow = (left: DockerResourceRow, right: DockerResourceRow) =>
  JSON.stringify({ ...left, updatedAtMs: 0 }) === JSON.stringify({ ...right, updatedAtMs: 0 });

interface DbAccessRow {
  readonly engine_id: string;
  readonly thread_id: string;
  readonly kind: DockerAccessKind;
  readonly docker_id: string;
  readonly created_at: number;
  readonly granted_at: number;
  readonly start_checked: number;
  readonly bind_roots: string;
  readonly replacement_of: string | null;
}

const accessFromDb = (row: DbAccessRow): DockerAccessRow => ({
  engineId: row.engine_id,
  threadId: row.thread_id === "" ? null : (row.thread_id as ThreadId),
  kind: row.kind,
  dockerId: row.docker_id,
  createdAtMs: Number(row.created_at),
  grantedAtMs: Number(row.granted_at),
  startChecked: Number(row.start_checked) === 1,
  bindRoots: stringArray(row.bind_roots),
  replacementOf: row.replacement_of,
});

const sameAccessRow = (left: DockerAccessRow, right: DockerAccessRow) =>
  JSON.stringify(left) === JSON.stringify(right);

/** Past this many access changes kept for a retry, one warning says the database keeps failing. */
const DOCKER_PENDING_ACCESS_WARN = 1024;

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

  const accessMirrors = new Map<string, Map<string, Map<string, DockerAccessRow>>>();
  /**
   * Access rows the mirror changed and the database hasn't caught up with, one per row, so the
   * latest intent wins. `intended` is what to write while the engine's mirror isn't loaded
   * (undefined: delete); once it is, the mirror is. An entry goes only after a write that started
   * from its own generation commits, so a change made while that write ran waits for its own.
   */
  interface PendingAccess {
    readonly at: DockerAccessRow;
    readonly intended: DockerAccessRow | undefined;
    readonly generation: number;
  }
  const pendingAccess = new Map<string, PendingAccess>();
  let pendingGeneration = 0;
  let pendingWarned = false;
  const pendingKey = (row: DockerAccessRow) =>
    `${row.engineId}\u0000${dockerAccessThreadKey(row.threadId)}\u0000${dockerRowKey(row.kind, row.dockerId)}`;

  const access = Effect.fn("DockerResources.access")(function* (engineId: string) {
    const loaded = accessMirrors.get(engineId);
    if (loaded !== undefined) return loaded as DockerAccessRows;
    return yield* loading.withPermit(
      Effect.gen(function* () {
        const again = accessMirrors.get(engineId);
        if (again !== undefined) return again as DockerAccessRows;
        // Unread is not empty: a revoke would find nothing to end and answer success.
        const found = yield* sql<DbAccessRow>`
          SELECT * FROM docker_access WHERE engine_id = ${engineId}
        `.pipe(NodeSqliteClient.readOnly, Effect.mapError(sqlError("readDockerAccess")));
        const mirror = new Map<string, Map<string, DockerAccessRow>>();
        for (const row of found.map(accessFromDb)) {
          const key = dockerRowKey(row.kind, row.dockerId);
          const byThread = mirror.get(key) ?? new Map<string, DockerAccessRow>();
          byThread.set(dockerAccessThreadKey(row.threadId), row);
          mirror.set(key, byThread);
        }
        // Changes made before this load whose write failed are still the latest word.
        for (const { at, intended } of pendingAccess.values()) {
          if (at.engineId !== engineId) continue;
          const key = dockerRowKey(at.kind, at.dockerId);
          const byThread = mirror.get(key) ?? new Map<string, DockerAccessRow>();
          if (intended === undefined) byThread.delete(dockerAccessThreadKey(at.threadId));
          else byThread.set(dockerAccessThreadKey(at.threadId), intended);
          if (byThread.size === 0) mirror.delete(key);
          else mirror.set(key, byThread);
        }
        accessMirrors.set(engineId, mirror);
        return mirror as DockerAccessRows;
      }),
    );
  });
  const accessMirror = (engineId: string) =>
    access(engineId).pipe(Effect.map((rows) => rows as Map<string, Map<string, DockerAccessRow>>));

  const writeAccess = (row: DockerAccessRow) => sql`
    INSERT INTO docker_access (
      engine_id, thread_id, kind, docker_id, created_at, granted_at, start_checked, bind_roots,
      replacement_of
    ) VALUES (
      ${row.engineId}, ${dockerAccessThreadKey(row.threadId)}, ${row.kind}, ${row.dockerId},
      ${row.createdAtMs}, ${row.grantedAtMs}, ${row.startChecked ? 1 : 0},
      ${JSON.stringify(row.bindRoots)}, ${row.replacementOf}
    )
    ON CONFLICT (engine_id, thread_id, kind, docker_id) DO UPDATE SET
      created_at = excluded.created_at,
      granted_at = excluded.granted_at,
      start_checked = excluded.start_checked,
      bind_roots = excluded.bind_roots,
      replacement_of = excluded.replacement_of
  `;

  const setInMirror = (row: DockerAccessRow) => {
    const mirror = accessMirrors.get(row.engineId);
    if (mirror === undefined) return;
    const key = dockerRowKey(row.kind, row.dockerId);
    const byThread = mirror.get(key) ?? new Map<string, DockerAccessRow>();
    byThread.set(dockerAccessThreadKey(row.threadId), row);
    mirror.set(key, byThread);
  };

  /** A rebuilt service's row stays as a check-only row; any other goes. */
  const endInMirror = (threadId: ThreadId, row: DockerAccessRow) => {
    const mirror = accessMirrors.get(row.engineId);
    if (mirror === undefined) return;
    const key = dockerRowKey(row.kind, row.dockerId);
    const byThread = mirror.get(key) ?? new Map<string, DockerAccessRow>();
    byThread.delete(threadId);
    if (row.replacementOf !== null) byThread.set("", { ...row, threadId: null });
    if (byThread.size === 0) mirror.delete(key);
    else mirror.set(key, byThread);
  };

  // Never capped: one entry per access row changed while writes fail, so the rows bound it, and
  // a dropped end would let a revoked grant come back from the database.
  const markPending = (at: DockerAccessRow, intended: DockerAccessRow | undefined) => {
    pendingAccess.set(pendingKey(at), { at, intended, generation: (pendingGeneration += 1) });
  };
  const liveAccess = (at: DockerAccessRow) =>
    accessMirrors
      .get(at.engineId)
      ?.get(dockerRowKey(at.kind, at.dockerId))
      ?.get(dockerAccessThreadKey(at.threadId));

  const flushAccess: Effect.Effect<void, PersistenceSqlError> = Effect.suspend(() => {
    const taken = [...pendingAccess.values()];
    if (taken.length === 0) return Effect.void;
    const quiet = pendingWarned || taken.length <= DOCKER_PENDING_ACCESS_WARN;
    if (!quiet) pendingWarned = true;
    return sql
      .withTransaction(
        Effect.forEach(
          taken,
          ({ at, intended }) =>
            Effect.suspend(() => {
              const row = accessMirrors.has(at.engineId) ? liveAccess(at) : intended;
              return row !== undefined
                ? writeAccess(row)
                : sql`
                    DELETE FROM docker_access
                    WHERE engine_id = ${at.engineId}
                      AND thread_id = ${dockerAccessThreadKey(at.threadId)}
                      AND kind = ${at.kind} AND docker_id = ${at.dockerId}
                  `;
            }),
          { discard: true },
        ),
      )
      .pipe(
        Effect.andThen(
          Effect.sync(() => {
            for (const { at, generation } of taken) {
              const key = pendingKey(at);
              if (pendingAccess.get(key)?.generation === generation) pendingAccess.delete(key);
            }
            if (pendingAccess.size === 0) pendingWarned = false;
          }),
        ),
        Effect.mapError(sqlError("writeDockerAccess")),
        Effect.ensuring(
          Effect.andThen(
            quiet
              ? Effect.void
              : Effect.logWarning("Many Docker access changes are waiting to be recorded.", {
                  pending: taken.length,
                }),
            PubSub.publishAll(
              changes,
              taken.map(({ at }) => ({
                engineId: at.engineId,
                kind: at.kind,
                dockerId: at.dockerId,
              })),
            ),
          ),
        ),
      );
  }).pipe(Effect.withSpan("DockerResources.flushAccess"));

  const grantInMirror = (rows: ReadonlyArray<DockerAccessRow>) => {
    for (const row of rows) {
      const existing = liveAccess(row);
      if (existing !== undefined && sameAccessRow(existing, row)) continue;
      setInMirror(row);
      markPending(row, row);
    }
  };

  const grantAccessNow = (rows: ReadonlyArray<DockerAccessRow>) =>
    Effect.sync(() => {
      grantInMirror(rows);
      return flushAccess;
    });

  const grantAccess = Effect.fn("DockerResources.grantAccess")(function* (
    rows: ReadonlyArray<DockerAccessRow>,
  ) {
    for (const engineId of new Set(rows.map((row) => row.engineId))) yield* access(engineId);
    yield* yield* grantAccessNow(rows);
  });

  const endAccessNow = (threadId: ThreadId, rows: ReadonlyArray<DockerAccessRow>) =>
    Effect.sync(() => {
      for (const row of rows) {
        endInMirror(threadId, row);
        markPending({ ...row, threadId }, undefined);
        if (row.replacementOf !== null) {
          const checkOnly = { ...row, threadId: null };
          markPending(checkOnly, checkOnly);
        }
      }
      return flushAccess;
    });

  const unsavedAccessEnds = (threadId: ThreadId) =>
    Effect.sync(() =>
      [...pendingAccess.values()].flatMap(({ at, intended }) =>
        at.threadId === threadId &&
        (accessMirrors.has(at.engineId) ? liveAccess(at) : intended) === undefined
          ? [at]
          : [],
      ),
    );

  const updateAccess = Effect.fn("DockerResources.updateAccess")(function* (
    grant: DockerAccessRow,
    patch: DockerAccessPatch,
  ) {
    // Checked and applied in one synchronous step, so no revoke or grant lands in between.
    yield* Effect.sync(() => {
      const live = liveAccess(grant);
      if (
        live !== undefined &&
        live.grantedAtMs === grant.grantedAtMs &&
        live.createdAtMs === grant.createdAtMs
      ) {
        grantInMirror([{ ...live, ...patch }]);
      }
    });
    yield* flushAccess;
  });

  const removeAccess = Effect.fn("DockerResources.removeAccess")(function* (
    engineId: string,
    keys: ReadonlyArray<{
      readonly kind: DockerAccessKind;
      readonly dockerId: string;
      readonly threadId?: ThreadId | null;
    }>,
  ) {
    const mirror = yield* accessMirror(engineId);
    const present: Array<DockerAccessRow> = [];
    for (const key of keys) {
      const byThread = mirror.get(dockerRowKey(key.kind, key.dockerId));
      if (byThread === undefined) continue;
      if (key.threadId === undefined) present.push(...byThread.values());
      else {
        const row = byThread.get(dockerAccessThreadKey(key.threadId));
        if (row !== undefined) present.push(row);
      }
    }
    if (present.length === 0) return;
    yield* sql
      .withTransaction(
        Effect.forEach(
          present,
          (row) => sql`
            DELETE FROM docker_access
            WHERE engine_id = ${engineId} AND thread_id = ${dockerAccessThreadKey(row.threadId)}
              AND kind = ${row.kind} AND docker_id = ${row.dockerId}
          `,
          { discard: true },
        ),
      )
      .pipe(Effect.mapError(sqlError("removeDockerAccess")));
    for (const row of present) {
      const key = dockerRowKey(row.kind, row.dockerId);
      const byThread = mirror.get(key);
      byThread?.delete(dockerAccessThreadKey(row.threadId));
      if (byThread?.size === 0) mirror.delete(key);
      yield* publish({ engineId, kind: row.kind, dockerId: row.dockerId });
    }
  });

  const write = (row: DockerResourceRow) => sql`
    INSERT INTO docker_resources (
      engine_id, kind, docker_id, created_at, owner_kind, thread_id, project_id, origin,
      adopted, shared, keep, stopped_by, remove_after, tags, start_checked, bind_roots,
      intermediates, updated_at
    ) VALUES (
      ${row.engineId}, ${row.kind}, ${row.dockerId}, ${row.createdAtMs}, ${row.owner.kind},
      ${row.owner.kind === "thread" ? row.owner.threadId : null}, ${row.owner.projectId},
      ${row.origin}, ${row.adopted ? 1 : 0}, ${row.shared ? 1 : 0}, ${row.keep},
      ${row.stoppedBy}, ${row.removeAfterMs}, ${JSON.stringify(row.tags)},
      ${row.startChecked ? 1 : 0}, ${JSON.stringify(row.bindRoots)},
      ${JSON.stringify(row.intermediates)}, ${row.updatedAtMs}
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
      intermediates = excluded.intermediates,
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
    keys: ReadonlyArray<{
      readonly kind: DockerRowKind;
      readonly dockerId: string;
      readonly createdAtMs?: number;
    }>,
  ) {
    const mirror = (yield* rows(engineId)) as Map<string, DockerResourceRow>;
    const present = keys.filter(({ kind, dockerId, createdAtMs }) => {
      const row = mirror.get(dockerRowKey(kind, dockerId));
      return row !== undefined && (createdAtMs === undefined || row.createdAtMs === createdAtMs);
    });
    if (present.length === 0) return;
    yield* sql
      .withTransaction(
        Effect.forEach(
          present,
          ({ kind, dockerId, createdAtMs }) =>
            createdAtMs === undefined
              ? sql`
                  DELETE FROM docker_resources
                  WHERE engine_id = ${engineId} AND kind = ${kind} AND docker_id = ${dockerId}
                `
              : sql`
                  DELETE FROM docker_resources
                  WHERE engine_id = ${engineId} AND kind = ${kind} AND docker_id = ${dockerId}
                    AND created_at = ${createdAtMs}
                `,
          { discard: true },
        ),
      )
      .pipe(Effect.mapError(sqlError("removeDockerResources")));
    // A row recorded for a replacement while the delete awaited SQL stays, as it did in SQL.
    for (const { kind, dockerId, createdAtMs } of present) {
      const key = dockerRowKey(kind, dockerId);
      const row = mirror.get(key);
      if (row !== undefined && (createdAtMs === undefined || row.createdAtMs === createdAtMs)) {
        mirror.delete(key);
      }
    }
    yield* PubSub.publishAll(
      changes,
      present.map(({ kind, dockerId }) => ({ engineId, kind, dockerId })),
    );
  });

  const endAccess = Effect.fn("DockerResources.endAccess")(function* (
    threadId: ThreadId,
    keys?: ReadonlyArray<{
      readonly engineId: string;
      readonly kind: DockerAccessKind;
      readonly dockerId: string;
    }>,
  ) {
    const found = yield* sql<DbAccessRow>`
      SELECT * FROM docker_access WHERE thread_id = ${threadId}
    `.pipe(NodeSqliteClient.readOnly, Effect.mapError(sqlError("readThreadDockerAccess")));
    // A loaded engine's mirror is the latest word, written or not; the database answers for the rest.
    const byRow = new Map<string, DockerAccessRow>();
    for (const row of found.map(accessFromDb)) {
      if (!accessMirrors.has(row.engineId)) byRow.set(pendingKey(row), row);
    }
    for (const { at, intended } of pendingAccess.values()) {
      if (at.threadId !== threadId || accessMirrors.has(at.engineId)) continue;
      if (intended === undefined) byRow.delete(pendingKey(at));
      else byRow.set(pendingKey(at), intended);
    }
    for (const mirror of accessMirrors.values()) {
      for (const byThread of mirror.values()) {
        const row = byThread.get(threadId);
        if (row !== undefined) byRow.set(pendingKey(row), row);
      }
    }
    const ended = [...byRow.values()].filter(
      (row) =>
        keys === undefined ||
        keys.some(
          (key) =>
            key.engineId === row.engineId && key.kind === row.kind && key.dockerId === row.dockerId,
        ),
    );
    yield* yield* endAccessNow(threadId, ended);
    return ended;
  });

  const threadRows = Effect.fn("DockerResources.threadRows")(function* (threadId: ThreadId) {
    const found = yield* sql<DbRow>`
      SELECT * FROM docker_resources WHERE thread_id = ${threadId}
    `.pipe(NodeSqliteClient.readOnly, Effect.mapError(sqlError("readThreadDockerResources")));
    return found.map(fromDb);
  });

  const projectRows = Effect.fn("DockerResources.projectRows")(function* (projectId: ProjectId) {
    const found = yield* sql<DbRow>`
      SELECT * FROM docker_resources WHERE project_id = ${projectId}
    `.pipe(NodeSqliteClient.readOnly, Effect.mapError(sqlError("readProjectDockerResources")));
    return found.map(fromDb);
  });

  const projectIds = sql<{ readonly project_id: string }>`
    SELECT DISTINCT project_id FROM docker_resources
  `.pipe(
    NodeSqliteClient.readOnly,
    Effect.map((found) => found.map((row) => row.project_id as ProjectId)),
    Effect.mapError(sqlError("readDockerProjectIds")),
    Effect.withSpan("DockerResources.projectIds"),
  );

  const nextRemovalAt = (engineId: string | null) =>
    sql<{ readonly at: number | null }>`
      SELECT MIN(remove_after) AS at FROM docker_resources
      WHERE remove_after IS NOT NULL
        AND ${engineId === null ? sql`1 = 1` : sql`engine_id = ${engineId}`}
    `.pipe(
      NodeSqliteClient.readOnly,
      Effect.map((found) => (found[0]?.at == null ? null : Number(found[0].at))),
      Effect.mapError(sqlError("findNextDockerRemoval")),
      Effect.withSpan("DockerResources.nextRemovalAt"),
    );

  const dueRows = Effect.fn("DockerResources.dueRows")(function* (
    engineId: string,
    nowMs: number,
    limit: number,
  ) {
    const found = yield* sql<DbRow>`
      SELECT * FROM docker_resources
      WHERE remove_after IS NOT NULL AND remove_after <= ${nowMs} AND engine_id = ${engineId}
      ORDER BY
        CASE kind WHEN 'container' THEN 0 WHEN 'network' THEN 1 WHEN 'volume' THEN 2
          WHEN 'image' THEN 3 ELSE 4 END,
        remove_after
      LIMIT ${limit}
    `.pipe(NodeSqliteClient.readOnly, Effect.mapError(sqlError("readDueDockerRemovals")));
    return found.map(fromDb);
  });

  const apply = Effect.fn("DockerResources.apply")(function* (input: {
    readonly write: ReadonlyArray<DockerResourceRow>;
    readonly remove: ReadonlyArray<DockerRowChange>;
  }) {
    const writes: Array<DockerResourceRow> = [];
    for (const row of input.write) {
      const existing = (yield* rows(row.engineId)).get(dockerRowKey(row.kind, row.dockerId));
      if (existing === undefined || !sameRow(existing, row)) writes.push(row);
    }
    if (writes.length === 0 && input.remove.length === 0) return;
    yield* sql
      .withTransaction(
        Effect.gen(function* () {
          for (const row of writes) yield* write(row);
          for (const key of input.remove) {
            yield* sql`
              DELETE FROM docker_resources
              WHERE engine_id = ${key.engineId} AND kind = ${key.kind}
                AND docker_id = ${key.dockerId}
            `;
          }
        }),
      )
      .pipe(Effect.mapError(sqlError("applyDockerResources")));
    // The mirror takes the whole change before anyone hears of it: a reader woken by the first
    // change must not find the rest of the transaction missing.
    for (const row of writes) {
      ((yield* rows(row.engineId)) as Map<string, DockerResourceRow>).set(
        dockerRowKey(row.kind, row.dockerId),
        row,
      );
    }
    for (const key of input.remove) {
      ((yield* rows(key.engineId)) as Map<string, DockerResourceRow>).delete(
        dockerRowKey(key.kind, key.dockerId),
      );
    }
    yield* PubSub.publishAll(changes, [
      ...writes.map((row) => ({ engineId: row.engineId, kind: row.kind, dockerId: row.dockerId })),
      ...input.remove,
    ]);
  });

  // A start-checked grant still pending is in the mirror only: SQL alone would let the watcher go.
  const anyStartChecked = Effect.suspend(() => {
    for (const { at, intended } of pendingAccess.values()) {
      const row = accessMirrors.has(at.engineId) ? liveAccess(at) : intended;
      if (row?.startChecked === true) return Effect.succeed(true);
    }
    return sql<{ readonly found: number }>`
      SELECT 1 AS found FROM docker_resources WHERE start_checked = 1
      UNION ALL
      SELECT 1 AS found FROM docker_access WHERE start_checked = 1
      LIMIT 1
    `.pipe(
      NodeSqliteClient.readOnly,
      Effect.map((found) => found.length > 0),
      Effect.mapError(sqlError("findStartCheckedDockerResources")),
    );
  }).pipe(Effect.withSpan("DockerResources.anyStartChecked"));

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

  interface HelperMirror {
    readonly rows: Map<string, DockerHelperRow>;
    readonly ids: Set<string>;
    imageId: string | null;
  }
  const helperChanges = yield* PubSub.unbounded<DockerRowChange>();
  const helperMirrors = new Map<string, HelperMirror>();
  const helperMirror = Effect.fn("DockerResources.helpers")(function* (engineId: string) {
    const loaded = helperMirrors.get(engineId);
    if (loaded !== undefined) return loaded;
    return yield* loading.withPermit(
      Effect.gen(function* () {
        const again = helperMirrors.get(engineId);
        if (again !== undefined) return again;
        const read = yield* Effect.all([
          sql<{
            readonly name: string;
            readonly volume_name: string;
            readonly volume_created_at: number;
            readonly container_id: string | null;
            readonly created_at: number;
          }>`SELECT * FROM docker_helpers WHERE engine_id = ${engineId}`,
          sql<{ readonly image_id: string }>`
            SELECT image_id FROM docker_helper_images WHERE engine_id = ${engineId}
          `,
        ]).pipe(
          NodeSqliteClient.readOnly,
          // Unreadable rows leave helpers showing as yours until the next read.
          Effect.catch((cause) =>
            Effect.logWarning("Could not read Docker volume helpers.", cause).pipe(Effect.as(null)),
          ),
        );
        const mirror: HelperMirror = { rows: new Map(), ids: new Set(), imageId: null };
        if (read === null) return mirror;
        const [helperRows, images] = read;
        for (const row of helperRows) {
          mirror.rows.set(row.name, {
            engineId,
            name: row.name,
            volumeName: row.volume_name,
            volumeCreatedAtMs: Number(row.volume_created_at),
            containerId: row.container_id,
            createdAtMs: Number(row.created_at),
          });
          if (row.container_id !== null) mirror.ids.add(row.container_id);
        }
        mirror.imageId = images[0]?.image_id ?? null;
        helperMirrors.set(engineId, mirror);
        return mirror;
      }),
    );
  });
  const helpers = (engineId: string) =>
    helperMirror(engineId).pipe(Effect.map((mirror): DockerHelpers => mirror));

  const recordHelper = Effect.fn("DockerResources.recordHelper")(function* (row: DockerHelperRow) {
    const mirror = yield* helperMirror(row.engineId);
    yield* sql`
      INSERT INTO docker_helpers (
        engine_id, name, volume_name, volume_created_at, container_id, created_at
      ) VALUES (
        ${row.engineId}, ${row.name}, ${row.volumeName}, ${row.volumeCreatedAtMs},
        ${row.containerId}, ${row.createdAtMs}
      )
    `.pipe(Effect.mapError(sqlError("recordDockerHelper")));
    mirror.rows.set(row.name, row);
    if (row.containerId !== null) mirror.ids.add(row.containerId);
  });

  const setHelperContainer = Effect.fn("DockerResources.setHelperContainer")(function* (
    engineId: string,
    name: string,
    containerId: string,
  ) {
    const mirror = yield* helperMirror(engineId);
    const row = mirror.rows.get(name);
    if (row === undefined || row.containerId === containerId) return;
    yield* sql`
      UPDATE docker_helpers SET container_id = ${containerId}
      WHERE engine_id = ${engineId} AND name = ${name}
    `.pipe(Effect.mapError(sqlError("setDockerHelperContainer")));
    mirror.rows.set(name, { ...row, containerId });
    mirror.ids.add(containerId);
    yield* PubSub.publish(helperChanges, {
      engineId,
      kind: "container" as const,
      dockerId: containerId,
    });
  });

  const removeHelper = Effect.fn("DockerResources.removeHelper")(function* (
    engineId: string,
    name: string,
  ) {
    const mirror = yield* helperMirror(engineId);
    const row = mirror.rows.get(name);
    if (row === undefined) return;
    yield* sql`
      DELETE FROM docker_helpers WHERE engine_id = ${engineId} AND name = ${name}
    `.pipe(Effect.mapError(sqlError("removeDockerHelper")));
    mirror.rows.delete(name);
    if (row.containerId !== null) mirror.ids.delete(row.containerId);
  });

  const setHelperImage = Effect.fn("DockerResources.setHelperImage")(function* (
    engineId: string,
    imageId: string,
  ) {
    const mirror = yield* helperMirror(engineId);
    if (mirror.imageId === imageId) return;
    yield* sql`
      INSERT INTO docker_helper_images (engine_id, image_id) VALUES (${engineId}, ${imageId})
      ON CONFLICT (engine_id) DO UPDATE SET image_id = excluded.image_id
    `.pipe(Effect.mapError(sqlError("setDockerHelperImage")));
    mirror.imageId = imageId;
    yield* PubSub.publish(helperChanges, { engineId, kind: "image" as const, dockerId: imageId });
  });

  return DockerResources.of({
    helpers,
    recordHelper,
    setHelperContainer,
    removeHelper,
    setHelperImage,
    subscribeHelperChanges: PubSub.subscribe(helperChanges),
    rows,
    record,
    update,
    remove,
    access,
    grantAccess,
    grantAccessNow,
    updateAccess,
    removeAccess,
    endAccess,
    endAccessNow,
    unsavedAccessEnds,
    flushAccess,
    threadRows,
    projectRows,
    projectIds,
    nextRemovalAt,
    dueRows,
    apply,
    subscribeChanges: PubSub.subscribe(changes),
    anyStartChecked,
    withTurns,
    watchNames,
    sawTag,
  });
});

export const layer = Layer.effect(DockerResources, make);
