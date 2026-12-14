import {
  type ModelSelection,
  OrchestratorMcpDelegationModelRole,
  type ThreadId,
} from "@noli/contracts";
import * as Clock from "effect/Clock";
import * as Context from "effect/Context";
import * as Effect from "effect/Effect";
import * as Layer from "effect/Layer";
import * as Schema from "effect/Schema";
import type * as SqlError from "effect/sql/SqlError";

import * as FleetDatabase from "../fleet/FleetDatabase.ts";

export type RoleThreadRole = OrchestratorMcpDelegationModelRole;

const isRole = Schema.is(OrchestratorMcpDelegationModelRole);

export interface RoleThreadMark {
  readonly threadId: ThreadId;
  readonly role: RoleThreadRole;
  readonly parentThreadId: ThreadId;
}

/**
 * Delegated children started on a routing role. They run read-only for their whole life, resumes
 * after a restart included, so the mark is durable and written before the child is dispatched.
 * Reads come from memory: the runtime policy, MCP credentials and fallback ask on every turn.
 */
export class RoleThreads extends Context.Service<
  RoleThreads,
  {
    /** Idempotent; a thread keeps the role it was first marked with. */
    readonly mark: (input: RoleThreadMark) => Effect.Effect<void, SqlError.SqlError>;
    readonly roleOf: (threadId: ThreadId) => Effect.Effect<RoleThreadRole | undefined>;
    /** Drops a deleted thread's mark; deleted threads never run again. */
    readonly forget: (threadId: ThreadId) => Effect.Effect<void, SqlError.SqlError>;
  }
>()("noli/roles/RoleThreads") {}

interface RoleThreadStore {
  readonly insert: (input: RoleThreadMark) => Effect.Effect<void, SqlError.SqlError>;
  readonly remove: (threadId: ThreadId) => Effect.Effect<void, SqlError.SqlError>;
}

const fromMap = (marked: Map<ThreadId, RoleThreadRole>, store: RoleThreadStore) =>
  RoleThreads.of({
    mark: Effect.fn("RoleThreads.mark")(function* (input) {
      if (marked.has(input.threadId)) return;
      yield* store.insert(input);
      marked.set(input.threadId, input.role);
    }),
    roleOf: Effect.fn("RoleThreads.roleOf")((threadId) => Effect.sync(() => marked.get(threadId))),
    forget: Effect.fn("RoleThreads.forget")(function* (threadId) {
      if (!marked.has(threadId)) return;
      yield* store.remove(threadId);
      marked.delete(threadId);
    }),
  });

const make = Effect.gen(function* () {
  const { sql } = yield* FleetDatabase.FleetDatabase;
  const rows = yield* sql<{ readonly thread_id: ThreadId; readonly role: string }>`
    SELECT thread_id, role FROM role_threads
  `.pipe(Effect.orDie);
  const marked = new Map<ThreadId, RoleThreadRole>();
  for (const row of rows) {
    if (isRole(row.role)) marked.set(row.thread_id, row.role);
  }
  return fromMap(marked, {
    insert: Effect.fnUntraced(function* (input) {
      const now = yield* Clock.currentTimeMillis;
      yield* sql`
        INSERT INTO role_threads (thread_id, role, parent_thread_id, created_at_ms)
        VALUES (${input.threadId}, ${input.role}, ${input.parentThreadId}, ${now})
        ON CONFLICT (thread_id) DO NOTHING
      `;
    }),
    remove: (threadId) =>
      sql`DELETE FROM role_threads WHERE thread_id = ${threadId}`.pipe(Effect.asVoid),
  });
});

export const layer = Layer.effect(RoleThreads, make);

/** In memory, for tests that do not restart. */
export const layerTest = (marked: ReadonlyArray<readonly [ThreadId, RoleThreadRole]> = []) =>
  Layer.sync(RoleThreads, () =>
    fromMap(new Map(marked), { insert: () => Effect.void, remove: () => Effect.void }),
  );

/**
 * The models a failed role turn may move to. A council seat stays on its own model, on another
 * account only, so two seats never end up on one model; review keeps the thread's chain.
 */
export const roleFallbackChain = (
  role: RoleThreadRole | undefined,
  chain: ReadonlyArray<ModelSelection>,
): ReadonlyArray<ModelSelection> => (role?.startsWith("council-") === true ? [] : chain);
