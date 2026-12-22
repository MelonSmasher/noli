import * as Effect from "effect/Effect";
import * as SqlClient from "effect/sql/SqlClient";

export default Effect.gen(function* () {
  const sql = yield* SqlClient.SqlClient;
  // The record of ownership: one row per Docker resource a thread made, built, pulled or adopted
  // through Noli. Labels on the resource are for people; this row decides. A volume is identified
  // by its name plus `created_at` (Docker's CreatedAt), everything else by its full ID. A tag-only
  // row (kind `tag`) holds a thread's name on an image that isn't its own, keyed `<image ID> <name>`.
  yield* sql`
    CREATE TABLE docker_resources (
      engine_id TEXT NOT NULL,
      kind TEXT NOT NULL CHECK (kind IN ('container', 'image', 'volume', 'network', 'tag')),
      docker_id TEXT NOT NULL,
      created_at INTEGER NOT NULL,
      owner_kind TEXT NOT NULL CHECK (owner_kind IN ('thread', 'project')),
      thread_id TEXT,
      project_id TEXT NOT NULL,
      origin TEXT NOT NULL CHECK (origin IN ('agent', 'terminal')),
      adopted INTEGER NOT NULL DEFAULT 0,
      shared INTEGER NOT NULL DEFAULT 0,
      keep TEXT CHECK (keep IN ('user', 'agent')),
      stopped_by TEXT CHECK (stopped_by IN ('archive')),
      remove_after INTEGER,
      tags TEXT NOT NULL DEFAULT '[]',
      start_checked INTEGER NOT NULL DEFAULT 0,
      bind_roots TEXT NOT NULL DEFAULT '[]',
      updated_at INTEGER NOT NULL,
      PRIMARY KEY (engine_id, kind, docker_id),
      CHECK ((owner_kind = 'thread') = (thread_id IS NOT NULL))
    ) WITHOUT ROWID
  `;
  yield* sql`CREATE INDEX docker_resources_thread ON docker_resources (engine_id, thread_id)`;
  yield* sql`CREATE INDEX docker_resources_project ON docker_resources (engine_id, project_id)`;
  yield* sql`
    CREATE INDEX docker_resources_remove_after ON docker_resources (remove_after)
    WHERE remove_after IS NOT NULL
  `;
  // The watcher runs while any container Docker may restart on its own needs its binds rechecked.
  yield* sql`
    CREATE INDEX docker_resources_start_checked ON docker_resources (engine_id)
    WHERE start_checked = 1
  `;
});
