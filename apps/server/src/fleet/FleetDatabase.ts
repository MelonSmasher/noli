import * as NodeSqliteClient from "@noli/shared/nodeSqliteClient";
import * as Context from "effect/Context";
import * as Effect from "effect/Effect";
import * as FileSystem from "effect/FileSystem";
import * as Layer from "effect/Layer";
import * as Path from "effect/Path";
import * as Migrator from "effect/sql/Migrator";
import * as SqlClient from "effect/sql/SqlClient";

import * as ServerConfig from "../config.ts";
import Migration0001 from "./Migrations/001_FleetJournal.ts";
import Migration0002 from "./Migrations/002_FleetPolicySnapshot.ts";
import Migration0003 from "./Migrations/003_FleetPeers.ts";
import Migration0004 from "./Migrations/004_FleetAccounts.ts";
import Migration0005 from "./Migrations/005_FleetSecrets.ts";
import Migration0006 from "./Migrations/006_ThreadReferences.ts";
import Migration0007 from "./Migrations/007_PriceCards.ts";
import Migration0008 from "./Migrations/008_UsageJudgeCalls.ts";
import Migration0009 from "./Migrations/009_UsageLedger.ts";
import Migration0010 from "./Migrations/010_FleetUsageRows.ts";
import Migration0011 from "./Migrations/011_RoleThreads.ts";
import Migration0012 from "./Migrations/012_FleetMembers.ts";
import Migration0013 from "./Migrations/013_AccountLimitReadings.ts";
import Migration0014 from "./Migrations/014_RequeueOverlongUsage.ts";
import Migration0015 from "./Migrations/015_AlignMachineGrants.ts";
import Migration0016 from "./Migrations/016_KnownMachines.ts";
import Migration0017 from "./Migrations/017_ThreadUsageTotals.ts";

/**
 * The fleet journal's own SQLite file with its own `fleet_migrations` ledger, so fork migrations
 * never share numbering with upstream's. Writes take `sql.withTransaction`; pure reads go through
 * `NodeSqliteClient.readOnly` to the reader pool.
 */
export class FleetDatabase extends Context.Service<
  FleetDatabase,
  { readonly sql: SqlClient.SqlClient }
>()("noli/fleet/FleetDatabase") {}

const migrate = Migrator.make({})({
  loader: Migrator.fromRecord({
    "1_FleetJournal": Migration0001,
    "2_FleetPolicySnapshot": Migration0002,
    "3_FleetPeers": Migration0003,
    "4_FleetAccounts": Migration0004,
    "5_FleetSecrets": Migration0005,
    "6_ThreadReferences": Migration0006,
    "7_PriceCards": Migration0007,
    "8_UsageJudgeCalls": Migration0008,
    "9_UsageLedger": Migration0009,
    "10_FleetUsageRows": Migration0010,
    "11_RoleThreads": Migration0011,
    "12_FleetMembers": Migration0012,
    "13_AccountLimitReadings": Migration0013,
    "14_RequeueOverlongUsage": Migration0014,
    "15_AlignMachineGrants": Migration0015,
    "16_KnownMachines": Migration0016,
    "17_ThreadUsageTotals": Migration0017,
  }),
  table: "fleet_migrations",
});

const setup = Effect.gen(function* () {
  const sql = yield* SqlClient.SqlClient;
  yield* sql`PRAGMA busy_timeout = 5000;`;
  yield* sql`PRAGMA foreign_keys = ON;`;
  yield* sql`PRAGMA journal_mode = WAL;`;
  yield* sql`PRAGMA synchronous = NORMAL;`;
  yield* migrate;
  return FleetDatabase.of({ sql });
}).pipe(Effect.withSpan("FleetDatabase.setup"));

const layerFromClient = (client: NodeSqliteClient.SqliteClientConfig) =>
  Layer.effect(FleetDatabase, setup).pipe(Layer.provide(NodeSqliteClient.layer(client)));

export const layer = Layer.unwrap(
  Effect.gen(function* () {
    const { stateDir } = yield* ServerConfig.ServerConfig;
    const fs = yield* FileSystem.FileSystem;
    const path = yield* Path.Path;
    yield* fs.makeDirectory(stateDir, { recursive: true });
    const filename = path.join(stateDir, "fleet.sqlite");
    return layerFromClient({
      filename,
      readerWorker: true,
      writerWorker: true,
      spanAttributes: { "db.name": "fleet.sqlite", "service.name": "noli-server" },
    });
  }),
);

export const layerMemory = layerFromClient({ filename: ":memory:" });
