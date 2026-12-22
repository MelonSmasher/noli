import * as Effect from "effect/Effect";
import * as SqlClient from "effect/sql/SqlClient";

export default Effect.gen(function* () {
  const sql = yield* SqlClient.SqlClient;
  // Archive, unarchive and delete read a thread's rows, and project removal a project's, on
  // every engine Noli has recorded, not only the one connected now.
  yield* sql`
    CREATE INDEX docker_resources_by_thread ON docker_resources (thread_id)
    WHERE thread_id IS NOT NULL
  `;
  yield* sql`CREATE INDEX docker_resources_by_project ON docker_resources (project_id)`;
  yield* sql`CREATE INDEX docker_access_by_thread ON docker_access (thread_id)`;
});
