import * as Effect from "effect/Effect";
import * as SqlClient from "effect/sql/SqlClient";

export default Effect.gen(function* () {
  const sql = yield* SqlClient.SqlClient;
  // Machines already paired for fleet sync, per direction: `dialed` for a server this machine
  // dials, `controller_sync` for a controller that syncs with it. A pairing not listed here is
  // new and shares every category; one listed keeps the choices already made for it.
  yield* sql`
    CREATE TABLE known_machines (
      machine_id TEXT NOT NULL,
      direction TEXT NOT NULL CHECK (direction IN ('dialed', 'controller_sync')),
      PRIMARY KEY (machine_id, direction)
    ) WITHOUT ROWID
  `;
  // A pin or a grant exists only for a machine that synced, so both are pairings from before.
  // The pairings Mesh lists are added once it first answers; until then nothing is granted.
  for (const source of [
    sql`SELECT transport AS peer FROM peers`,
    sql`SELECT DISTINCT peer FROM domain_grants`,
  ]) {
    const rows = yield* source;
    for (const { peer } of rows as ReadonlyArray<{ readonly peer: string }>) {
      const [direction, machine] = peer.startsWith("server.")
        ? ["dialed", peer.slice("server.".length)]
        : peer.startsWith("controller.")
          ? ["controller_sync", peer.slice("controller.".length)]
          : [undefined, undefined];
      if (direction === undefined || machine === "") continue;
      yield* sql`
        INSERT OR IGNORE INTO known_machines (machine_id, direction) VALUES (${machine}, ${direction})
      `;
    }
  }
});
