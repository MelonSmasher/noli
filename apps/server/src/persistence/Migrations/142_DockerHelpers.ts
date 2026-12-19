import * as Effect from "effect/Effect";
import * as SqlClient from "effect/sql/SqlClient";

export default Effect.gen(function* () {
  const sql = yield* SqlClient.SqlClient;
  // Volume files read a volume through a helper container that is never started. Its row is
  // written before the create (with a fresh name), so a crash between the two is still found and
  // removed at the next start; `container_id` is filled in once Docker answers.
  yield* sql`
    CREATE TABLE docker_helpers (
      engine_id TEXT NOT NULL,
      name TEXT NOT NULL,
      volume_name TEXT NOT NULL,
      volume_created_at INTEGER NOT NULL,
      container_id TEXT,
      created_at INTEGER NOT NULL,
      PRIMARY KEY (engine_id, name)
    ) WITHOUT ROWID
  `;
  // The empty image helpers are made from: Docker names its ID only when it loads it, and every
  // view hides it by that ID, also after its last helper is gone.
  yield* sql`
    CREATE TABLE docker_helper_images (
      engine_id TEXT PRIMARY KEY,
      image_id TEXT NOT NULL
    ) WITHOUT ROWID
  `;
});
