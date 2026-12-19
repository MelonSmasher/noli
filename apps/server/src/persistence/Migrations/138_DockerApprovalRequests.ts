import * as Effect from "effect/Effect";
import * as SqlClient from "effect/sql/SqlClient";

export default Effect.gen(function* () {
  const sql = yield* SqlClient.SqlClient;
  // Docker approvals are held in memory; at server start the ones left pending are closed.
  yield* sql`
    CREATE INDEX orchestration_v2_projection_runtime_requests_docker_pending_idx
    ON orchestration_v2_projection_runtime_requests(status)
    WHERE kind = 'docker'
  `;
});
