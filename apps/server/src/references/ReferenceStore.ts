import {
  decodeThreadReferenceGrant,
  MessageId,
  type ThreadId,
  type ThreadReferenceGrant,
} from "@noli/contracts";
import * as NodeSqliteClient from "@noli/shared/nodeSqliteClient";
import * as Context from "effect/Context";
import * as Effect from "effect/Effect";
import * as Exit from "effect/Exit";
import * as Layer from "effect/Layer";
import * as Option from "effect/Option";
import type * as SqlError from "effect/sql/SqlError";
import type * as Statement from "effect/sql/Statement";

import * as FleetDatabase from "../fleet/FleetDatabase.ts";

export const PENDING_REFERENCE_CAP = 1024;
const ABANDONED_RETENTION_MS = 24 * 60 * 60 * 1000;
const BATCH = 64;

export interface ReferenceRecord {
  readonly grant: ThreadReferenceGrant;
  readonly revoked: boolean;
  readonly activated: boolean;
  readonly confirmedSource: boolean;
  /** The destination message the grant was bound to when that message was found. */
  readonly messageId: MessageId | null;
  readonly storedAtMs: number;
}

/** Why a grant was not stored: it differs from or revokes one stored already, lapsed, or the cap. */
export type ReferenceStoreRefusal = "conflict" | "expired" | "capacity";

interface Row {
  readonly grant_json: string;
  readonly revoked: number;
  readonly activated: number;
  readonly confirmed_source: number;
  readonly message_id: string | null;
  readonly stored_at_ms: number;
}

/** Field order is fixed so that the same grant always stores the same text. */
const grantJson = (grant: ThreadReferenceGrant) =>
  JSON.stringify({
    referenceId: grant.referenceId,
    source: {
      environmentId: grant.source.environmentId,
      machineId: grant.source.machineId,
      threadId: grant.source.threadId,
    },
    destination: {
      environmentId: grant.destination.environmentId,
      machineId: grant.destination.machineId,
      threadId: grant.destination.threadId,
    },
    controllerId: grant.controllerId,
    controllerGeneration: grant.controllerGeneration,
    expiresAtMs: grant.expiresAtMs,
  });

const toRecord = (row: Row): Option.Option<ReferenceRecord> => {
  let parsed: unknown;
  try {
    parsed = JSON.parse(row.grant_json);
  } catch {
    return Option.none();
  }
  const grant = decodeThreadReferenceGrant(parsed);
  return Exit.isSuccess(grant)
    ? Option.some({
        grant: grant.value,
        revoked: row.revoked === 1,
        activated: row.activated === 1,
        confirmedSource: row.confirmed_source === 1,
        messageId: row.message_id === null ? null : MessageId.make(row.message_id),
        storedAtMs: row.stored_at_ms,
      })
    : Option.none();
};

const records = (rows: ReadonlyArray<Row>) => rows.flatMap((row) => Option.toArray(toRecord(row)));

/**
 * Durable grants on this machine. `issued` rows are grants this machine made as the source;
 * the others were imported by the destination thread here.
 */
export class ReferenceStore extends Context.Service<
  ReferenceStore,
  {
    readonly store: (
      grant: ThreadReferenceGrant,
      issued: boolean,
      nowMs: number,
    ) => Effect.Effect<ReferenceStoreRefusal | null, SqlError.SqlError>;
    /** The raw record, revoked and expired included. */
    readonly record: (
      referenceId: string,
      issued: boolean,
    ) => Effect.Effect<Option.Option<ReferenceRecord>, SqlError.SqlError>;
    /** Issued: the destination proved a message reached its agent. Imported: that message here did. */
    readonly activate: (
      referenceId: string,
      issued: boolean,
      messageId: MessageId | null,
    ) => Effect.Effect<void, SqlError.SqlError>;
    readonly bindMessage: (
      referenceId: string,
      messageId: MessageId,
    ) => Effect.Effect<void, SqlError.SqlError>;
    /** Revokes the row whose own end of the reference is `threadId`. */
    readonly revoke: (
      referenceId: string,
      threadId: ThreadId,
    ) => Effect.Effect<void, SqlError.SqlError>;
    /** A controller that paired again never revives what it was issued before. */
    readonly revokeController: (controllerId: string) => Effect.Effect<void, SqlError.SqlError>;
    readonly markConfirmed: (referenceId: string) => Effect.Effect<void, SqlError.SqlError>;
    /** Imported grants still open and not yet bound to a message that reached the agent. */
    readonly importedPending: (
      nowMs: number,
    ) => Effect.Effect<ReadonlyArray<ReferenceRecord>, SqlError.SqlError>;
    /** Imported grants active here whose source has not confirmed it yet. */
    readonly importedUnconfirmed: Effect.Effect<ReadonlyArray<ReferenceRecord>, SqlError.SqlError>;
    readonly issuedExpired: (
      nowMs: number,
    ) => Effect.Effect<ReadonlyArray<ReferenceRecord>, SqlError.SqlError>;
    /** Only after the destination said the grant is neither active nor pending. */
    readonly purgeUnused: (
      referenceId: string,
      nowMs: number,
    ) => Effect.Effect<void, SqlError.SqlError>;
    /**
     * Drops imported grants that lapsed a day ago before any message carried them; until then
     * their thread still shows them as expired.
     */
    readonly collectAbandoned: (nowMs: number) => Effect.Effect<void, SqlError.SqlError>;
    /** Whether any grant still waits on activation, confirmation or source collection. */
    readonly hasOpenWork: (nowMs: number) => Effect.Effect<boolean, SqlError.SqlError>;
  }
>()("noli/references/ReferenceStore") {}

const make = Effect.gen(function* () {
  const { sql } = yield* FleetDatabase.FleetDatabase;

  const collectAbandoned: ReferenceStore["Service"]["collectAbandoned"] = Effect.fn(
    "ReferenceStore.collectAbandoned",
  )(function* (nowMs) {
    yield* sql`
      DELETE FROM thread_references
      WHERE issued = 0 AND activated = 0 AND revoked = 0 AND message_id IS NULL
        AND expires_at_ms <= ${nowMs - ABANDONED_RETENTION_MS}
    `;
  });

  const store: ReferenceStore["Service"]["store"] = Effect.fn("ReferenceStore.store")(
    function* (grant, issued, nowMs) {
      const json = grantJson(grant);
      const flag = issued ? 1 : 0;
      return yield* sql.withTransaction(
        Effect.gen(function* () {
          const [existing] = yield* sql<{ readonly grant_json: string; readonly revoked: number }>`
            SELECT grant_json, revoked FROM thread_references
            WHERE reference_id = ${grant.referenceId} AND issued = ${flag}
          `;
          if (existing !== undefined) {
            return existing.revoked === 1 || existing.grant_json !== json ? "conflict" : null;
          }
          if (grant.expiresAtMs <= nowMs) return "expired";
          yield* collectAbandoned(nowMs);
          const [pending] = yield* sql<{ readonly count: number }>`
            SELECT count(*) AS count FROM thread_references WHERE activated = 0 AND revoked = 0
          `;
          if ((pending?.count ?? 0) >= PENDING_REFERENCE_CAP) return "capacity";
          // An issued row has no source to confirm to.
          yield* sql`
            INSERT INTO thread_references (
              reference_id, issued, grant_json, controller_id, expires_at_ms, stored_at_ms,
              confirmed_source
            ) VALUES (
              ${grant.referenceId}, ${flag}, ${json}, ${grant.controllerId}, ${grant.expiresAtMs},
              ${nowMs}, ${flag}
            )
          `;
          return null;
        }),
      );
    },
  );

  const selectRows = (where: Statement.Fragment) => sql<Row>`
    SELECT grant_json, revoked, activated, confirmed_source, message_id, stored_at_ms
    FROM thread_references ${where}
  `;

  return ReferenceStore.of({
    store,
    record: Effect.fn("ReferenceStore.record")(function* (referenceId, issued) {
      const rows = yield* NodeSqliteClient.readOnly(
        selectRows(sql`WHERE reference_id = ${referenceId} AND issued = ${issued ? 1 : 0}`),
      );
      return Option.flatMap(Option.fromNullishOr(rows[0]), toRecord);
    }),
    activate: Effect.fn("ReferenceStore.activate")(function* (referenceId, issued, messageId) {
      yield* issued
        ? sql`
            UPDATE thread_references SET activated = 1
            WHERE reference_id = ${referenceId} AND issued = 1 AND revoked = 0 AND activated = 0
          `
        : sql`
            UPDATE thread_references SET activated = 1, message_id = ${messageId}
            WHERE reference_id = ${referenceId} AND issued = 0 AND revoked = 0 AND activated = 0
          `;
    }),
    bindMessage: Effect.fn("ReferenceStore.bindMessage")(function* (referenceId, messageId) {
      yield* sql`
        UPDATE thread_references SET message_id = ${messageId}
        WHERE reference_id = ${referenceId} AND issued = 0 AND revoked = 0
          AND message_id IS NOT ${messageId}
      `;
    }),
    revoke: Effect.fn("ReferenceStore.revoke")(function* (referenceId, threadId) {
      yield* sql`
        UPDATE thread_references SET revoked = 1
        WHERE reference_id = ${referenceId} AND revoked = 0 AND (
          (issued = 1 AND json_extract(grant_json, '$.source.threadId') = ${threadId})
          OR (issued = 0 AND json_extract(grant_json, '$.destination.threadId') = ${threadId})
        )
      `;
    }),
    revokeController: Effect.fn("ReferenceStore.revokeController")(function* (controllerId) {
      yield* sql`
        UPDATE thread_references SET revoked = 1
        WHERE issued = 1 AND revoked = 0 AND controller_id = ${controllerId}
      `;
    }),
    markConfirmed: Effect.fn("ReferenceStore.markConfirmed")(function* (referenceId) {
      yield* sql`
        UPDATE thread_references SET confirmed_source = 1
        WHERE reference_id = ${referenceId} AND issued = 0 AND confirmed_source = 0
      `;
    }),
    importedPending: Effect.fn("ReferenceStore.importedPending")(function* (nowMs) {
      return records(
        yield* NodeSqliteClient.readOnly(
          selectRows(
            sql`WHERE issued = 0 AND activated = 0 AND revoked = 0
              AND (expires_at_ms > ${nowMs} OR message_id IS NOT NULL)
              ORDER BY expires_at_ms LIMIT ${BATCH}`,
          ),
        ),
      );
    }),
    importedUnconfirmed: NodeSqliteClient.readOnly(
      selectRows(
        sql`WHERE issued = 0 AND activated = 1 AND revoked = 0 AND confirmed_source = 0 LIMIT ${BATCH}`,
      ),
    ).pipe(Effect.map(records), Effect.withSpan("ReferenceStore.importedUnconfirmed")),
    issuedExpired: Effect.fn("ReferenceStore.issuedExpired")(function* (nowMs) {
      return records(
        yield* NodeSqliteClient.readOnly(
          selectRows(
            sql`WHERE issued = 1 AND activated = 0 AND revoked = 0 AND expires_at_ms <= ${nowMs} LIMIT ${BATCH}`,
          ),
        ),
      );
    }),
    purgeUnused: Effect.fn("ReferenceStore.purgeUnused")(function* (referenceId, nowMs) {
      yield* sql`
        DELETE FROM thread_references
        WHERE reference_id = ${referenceId} AND issued = 1 AND activated = 0 AND revoked = 0
          AND expires_at_ms <= ${nowMs}
      `;
    }),
    collectAbandoned,
    hasOpenWork: Effect.fn("ReferenceStore.hasOpenWork")(function* (nowMs) {
      const [row] = yield* NodeSqliteClient.readOnly(
        sql<{ readonly open: number }>`
          SELECT EXISTS (
            SELECT 1 FROM thread_references
            WHERE revoked = 0 AND (
              confirmed_source = 0
              OR (activated = 0 AND (issued = 1 OR expires_at_ms > ${nowMs} OR message_id IS NOT NULL))
            )
          ) AS open
        `,
      );
      return row?.open === 1;
    }),
  });
});

export const layer = Layer.effect(ReferenceStore, make);
