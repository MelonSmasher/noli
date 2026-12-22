import * as Effect from "effect/Effect";
import * as SqlClient from "effect/sql/SqlClient";

export default Effect.gen(function* () {
  const sql = yield* SqlClient.SqlClient;
  // The classic builder keeps each step's image as an untagged parent of the one it built. Docker
  // lists them only once that image is gone, and Noli removes images with `noprune`, so the parents
  // a thread's build made are recorded on its image and removed after it.
  yield* sql`
    ALTER TABLE docker_resources ADD COLUMN intermediates TEXT NOT NULL DEFAULT '[]'
  `;
});
