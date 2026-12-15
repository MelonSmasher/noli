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
  // A pin exists only for a transport that synced, so each is a pairing from before. Grants are
  // not a source: migration 015 writes them for directions that never paired. The pairings Mesh
  // lists are added from its first complete listing; until then nothing is granted.
  {
    const rows = yield* sql<{ readonly peer: string }>`SELECT transport AS peer FROM peers`;
    for (const { peer } of rows) {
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
