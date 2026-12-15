import * as Effect from "effect/Effect";
import * as SqlClient from "effect/sql/SqlClient";

export default Effect.gen(function* () {
  const sql = yield* SqlClient.SqlClient;
  // Turns whose ids or fields exceeded `fleet.usage`'s limits were dropped from the outbox and
  // never signed; they are sent again now that long values are shortened. Only rows the old
  // limits refused qualify, so nothing already published is signed twice. The ledger keeps raw
  // rows for 90 days, which bounds this one pass.
  yield* sql`
    INSERT OR IGNORE INTO fleet_usage_outbox (turn_id)
    SELECT turn_id FROM usage_ledger_turns
    WHERE length(turn_id) > 256 OR length(thread_id) > 256 OR length(run_id) > 256
      OR length(project_id) > 256 OR length(account_id) > 256 OR length(driver) > 256
      OR length(provider_instance_id) > 256 OR length(model) > 256
      OR length(reported_currency) > 256 OR length(price_card_id) > 256 OR length(status) > 256
      OR (models_json IS NOT NULL AND (json_array_length(models_json) > 32
        OR EXISTS (SELECT 1 FROM json_each(models_json) WHERE length(value) > 256)))
    ORDER BY finished_at_ms
  `;
});
