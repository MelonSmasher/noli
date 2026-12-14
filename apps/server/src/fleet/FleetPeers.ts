import { FLEET_DEFAULT_GROUP, type FleetBootstrap, type FleetRefusal } from "@noli/contracts";
import * as NodeSqliteClient from "@noli/shared/nodeSqliteClient";
import * as Clock from "effect/Clock";
import * as Context from "effect/Context";
import * as Effect from "effect/Effect";
import * as Layer from "effect/Layer";
import type * as SqlError from "effect/sql/SqlError";

import * as FleetDatabase from "./FleetDatabase.ts";
import * as FleetIdentity from "./FleetIdentity.ts";
import * as FleetJournal from "./FleetJournal.ts";
import * as FleetPolicy from "./FleetPolicy.ts";

export type FleetAdmission =
  | { readonly _tag: "Admitted"; readonly group: string }
  | { readonly _tag: "Refused"; readonly refusal: FleetRefusal };

export interface FleetPin {
  readonly author: string;
  /** The peer presented a different key; it stays out until a local administrator approves it. */
  readonly keyChanged: boolean;
  /** The author of that different key, while it waits for approval. */
  readonly pendingAuthor?: string;
}

/** Pinned fleet keys per Mesh transport, and the group two machines agree on. */
export class FleetPeers extends Context.Service<
  FleetPeers,
  {
    /** What this machine tells a peer: its key and the group it belongs to, if any. */
    readonly bootstrap: Effect.Effect<FleetBootstrap>;
    /**
     * Pins a first key, refuses a different one, and picks the group: this machine's, else the
     * peer's, else the default. Two different groups are refused.
     */
    readonly admit: (
      transport: string,
      bootstrap: FleetBootstrap,
    ) => Effect.Effect<FleetAdmission, SqlError.SqlError>;
    /** Local administrators only: accepts the key a peer presented after its pin. */
    readonly approveKey: (transport: string) => Effect.Effect<boolean, SqlError.SqlError>;
    readonly pins: Effect.Effect<ReadonlyMap<string, FleetPin>, SqlError.SqlError>;
    /** Members for these transports: pinned, with no unapproved key change. */
    readonly members: (
      transports: Iterable<string>,
    ) => Effect.Effect<ReadonlyMap<string, FleetJournal.FleetMember>, SqlError.SqlError>;
  }
>()("noli/fleet/FleetPeers") {}

const toBase64 = (bytes: Uint8Array) => Buffer.from(bytes).toString("base64");

const make = Effect.gen(function* () {
  const { sql } = yield* FleetDatabase.FleetDatabase;
  const identity = yield* FleetIdentity.FleetIdentity;
  const policy = yield* FleetPolicy.FleetPolicy;
  const ownKey = toBase64(identity.publicKey.bytes);

  const joinedGroup = policy.authority.pipe(
    Effect.map((authority) => (authority.group.startsWith("solo.") ? null : authority.group)),
  );

  const readPins = NodeSqliteClient.readOnly(
    sql<{
      readonly transport: string;
      readonly public_key: string;
      readonly pending_key: string | null;
    }>`
      SELECT transport, public_key, pending_key FROM peers
    `,
  );

  const admit: FleetPeers["Service"]["admit"] = Effect.fn("FleetPeers.admit")(
    function* (transport, bootstrap) {
      const member = FleetJournal.fleetMember(
        transport,
        Buffer.from(bootstrap.publicKey, "base64"),
      );
      if (member === undefined || member.author === identity.author) {
        return { _tag: "Refused", refusal: "invalid" } as const;
      }
      const [pinned] = yield* sql<{
        readonly public_key: string;
        readonly pending_key: string | null;
      }>`
      SELECT public_key, pending_key FROM peers WHERE transport = ${transport}
    `;
      if (pinned === undefined) {
        const nowMs = yield* Clock.currentTimeMillis;
        yield* sql`
        INSERT INTO peers (transport, public_key, pending_key, pinned_ms)
        VALUES (${transport}, ${bootstrap.publicKey}, NULL, ${nowMs})
      `;
      } else if (pinned.public_key !== bootstrap.publicKey) {
        if (pinned.pending_key !== bootstrap.publicKey) {
          yield* sql`UPDATE peers SET pending_key = ${bootstrap.publicKey} WHERE transport = ${transport}`;
        }
        return { _tag: "Refused", refusal: "key_changed" } as const;
      }
      const local = yield* joinedGroup;
      if (local !== null && bootstrap.group !== null && local !== bootstrap.group) {
        return { _tag: "Refused", refusal: "group_mismatch" } as const;
      }
      return { _tag: "Admitted", group: local ?? bootstrap.group ?? FLEET_DEFAULT_GROUP } as const;
    },
  );

  const approveKey: FleetPeers["Service"]["approveKey"] = Effect.fn("FleetPeers.approveKey")(
    function* (transport) {
      const nowMs = yield* Clock.currentTimeMillis;
      const updated = yield* sql<{ readonly transport: string }>`
        UPDATE peers SET public_key = pending_key, pending_key = NULL, pinned_ms = ${nowMs}
        WHERE transport = ${transport} AND pending_key IS NOT NULL
        RETURNING transport
      `;
      return updated.length > 0;
    },
  );

  const pins: FleetPeers["Service"]["pins"] = readPins.pipe(
    Effect.map((rows) => {
      const result = new Map<string, FleetPin>();
      for (const row of rows) {
        const member = FleetJournal.fleetMember(
          row.transport,
          Buffer.from(row.public_key, "base64"),
        );
        if (member !== undefined) {
          const pending =
            row.pending_key === null
              ? undefined
              : FleetJournal.fleetMember(row.transport, Buffer.from(row.pending_key, "base64"));
          result.set(row.transport, {
            author: member.author,
            keyChanged: row.pending_key !== null,
            ...(pending === undefined ? {} : { pendingAuthor: pending.author }),
          });
        }
      }
      return result;
    }),
    Effect.withSpan("FleetPeers.pins"),
  );

  const members: FleetPeers["Service"]["members"] = Effect.fn("FleetPeers.members")(
    function* (transports) {
      const wanted = new Set(transports);
      const result = new Map<string, FleetJournal.FleetMember>();
      for (const row of yield* readPins) {
        if (!wanted.has(row.transport) || row.pending_key !== null) continue;
        const member = FleetJournal.fleetMember(
          row.transport,
          Buffer.from(row.public_key, "base64"),
        );
        if (member !== undefined) result.set(row.transport, member);
      }
      return result;
    },
  );

  return FleetPeers.of({
    bootstrap: joinedGroup.pipe(Effect.map((group) => ({ publicKey: ownKey, group }))),
    admit,
    approveKey,
    pins,
    members,
  });
});

export const layer = Layer.effect(FleetPeers, make);
