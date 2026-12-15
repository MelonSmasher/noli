/**
 * Price cards for usage costs (port plan §6.1, after Noli's `pricing/card.rs`). Feed cards follow
 * the verified benchmark snapshot, so prices need no second fetch; a user card wins from its
 * effective time. Cards and versions are insert-only, so a pinned card id always explains its cost.
 */
// oxlint-disable-next-line effecttsgo/node-builtin-import -- card ids are SHA-256 digests.
import * as NodeCrypto from "node:crypto";

import {
  NonNegativeInt,
  type PriceCard,
  PriceModel,
  PriceRates,
  type PriceSource,
  type PriceView,
  type PricingStatus,
} from "@noli/contracts";
import * as NodeSqliteClient from "@noli/shared/nodeSqliteClient";
import * as Arr from "effect/Array";
import * as Clock from "effect/Clock";
import * as Context from "effect/Context";
import * as Effect from "effect/Effect";
import * as Layer from "effect/Layer";
import * as Ref from "effect/Ref";
import * as Schema from "effect/Schema";
import * as Semaphore from "effect/Semaphore";
import type * as SqlError from "effect/sql/SqlError";

import * as FleetDatabase from "../fleet/FleetDatabase.ts";
import * as BenchmarkFeed from "./BenchmarkFeed.ts";
import * as Benchmarks from "./benchmarks.ts";

const INSERT_BATCH = 256;

export class PricingError extends Schema.TaggedError<PricingError>()("PricingError", {
  reason: Schema.Literals(["backdated", "invalid"]),
  detail: Schema.String,
}) {
  override get message(): string {
    return this.detail;
  }
}

const cardOf = (model: string, rates: PriceRates, source: PriceSource): PriceCard => {
  const canonical = JSON.stringify({
    model,
    rates: {
      input: rates.input,
      output: rates.output,
      cacheRead: rates.cacheRead,
      cacheWrite: rates.cacheWrite,
    },
    source,
  });
  const digest = NodeCrypto.createHash("sha256").update(canonical).digest("hex");
  return { id: `rc_${digest}`, model, rates, source };
};

/** Token counts for one priced unit of work; `input` excludes cache reads and writes. */
export interface PricedTokens {
  readonly input: number;
  readonly output: number;
  readonly cacheRead: number;
  readonly cacheWrite: number;
}

/**
 * `partial` prices what it can and leaves out cache tokens the card has no rate for; `unknown`
 * has no card, or no input or output rate.
 */
export type PricedCost =
  | { readonly status: "known" | "partial"; readonly costMicros: number; readonly cardId: string }
  | { readonly status: "unknown"; readonly costMicros: null; readonly cardId: string | null };

export const costOf = (view: PriceView | undefined, tokens: PricedTokens): PricedCost => {
  if (view === undefined) return { status: "unknown", costMicros: null, cardId: null };
  const { id: cardId, rates } = view.card;
  if (rates.input === null || rates.output === null) {
    return { status: "unknown", costMicros: null, cardId };
  }
  let partial = false;
  let costMicros = tokens.input * rates.input + tokens.output * rates.output;
  for (const [count, rate] of [
    [tokens.cacheRead, rates.cacheRead],
    [tokens.cacheWrite, rates.cacheWrite],
  ] as const) {
    if (count === 0) continue;
    if (rate === null) partial = true;
    else costMicros += count * rate;
  }
  return { status: partial ? "partial" : "known", costMicros: Math.round(costMicros), cardId };
};

interface VersionRow {
  readonly card_id: string;
  readonly model: string;
  readonly source: PriceSource;
  readonly input: number | null;
  readonly output: number | null;
  readonly cache_read: number | null;
  readonly cache_write: number | null;
  readonly effective_from_ms: number;
}

export class Prices extends Context.Service<
  Prices,
  {
    /**
     * The card in force for `model` at `atMs`: a user card from its effective time, else the feed's.
     * A dated slug also finds its undated model's card; a context-suffixed one (`[1m]`) does not,
     * since long-context turns are billed at rates the feed does not carry.
     */
    readonly priceAt: (
      model: string,
      atMs: number,
    ) => Effect.Effect<PriceView | undefined, SqlError.SqlError>;
    /**
     * `priceAt` from the cards already recorded, without recording a new feed snapshot first: a
     * pure read, for estimates that must not wait on the writer.
     */
    readonly recordedPriceAt: (
      model: string,
      atMs: number,
    ) => Effect.Effect<PriceView | undefined, SqlError.SqlError>;
    /** Records a user price from `effectiveFromMs`, which may not be in the past. */
    readonly setUserPrice: (input: {
      readonly model: string;
      readonly rates: PriceRates;
      readonly effectiveFromMs: number;
    }) => Effect.Effect<PriceView, PricingError | SqlError.SqlError>;
    readonly status: Effect.Effect<PricingStatus>;
  }
>()("noli/routing/prices") {}

const decodeUserPrice = Schema.decodeUnknownEffect(
  Schema.Struct({ model: PriceModel, rates: PriceRates, effectiveFromMs: NonNegativeInt }),
);

export const make = Effect.gen(function* () {
  const { sql } = yield* FleetDatabase.FleetDatabase;
  const snapshots = yield* Benchmarks.BenchmarkSnapshots;
  const feed = yield* BenchmarkFeed.BenchmarkFeed;
  const recordedSnapshot = yield* Ref.make<string | undefined>(undefined);
  const recording = yield* Semaphore.make(1);

  const insertVersions = Effect.fn("Prices.insertVersions")(function* (
    cards: ReadonlyArray<{ readonly card: PriceCard; readonly effectiveFromMs: number }>,
    nowMs: number,
  ) {
    for (const batch of Arr.chunksOf(cards, INSERT_BATCH)) {
      yield* sql`INSERT OR IGNORE INTO price_cards ${sql.insert(
        Arr.map(batch, ({ card }) => ({
          card_id: card.id,
          model: card.model,
          source: card.source,
          input: card.rates.input,
          output: card.rates.output,
          cache_read: card.rates.cacheRead,
          cache_write: card.rates.cacheWrite,
        })),
      )}`;
      yield* sql`INSERT INTO price_versions ${sql.insert(
        Arr.map(batch, ({ card, effectiveFromMs }) => ({
          model: card.model,
          card_id: card.id,
          source: card.source,
          effective_from_ms: effectiveFromMs,
          created_at_ms: nowMs,
        })),
      )}`;
    }
  });

  // Runs only when the snapshot changed, and writes only cards that changed. A model's first feed
  // card covers earlier times too; a later one applies from when it was recorded.
  const recordFeed = Effect.gen(function* () {
    const snapshot = yield* snapshots.current;
    if ((yield* Ref.get(recordedSnapshot)) === snapshot.snapshotId) return;
    yield* recording.withPermits(1)(
      Effect.gen(function* () {
        if ((yield* Ref.get(recordedSnapshot)) === snapshot.snapshotId) return;
        const nowMs = yield* Clock.currentTimeMillis;
        yield* sql.withTransaction(
          Effect.gen(function* () {
            const latest = new Map(
              (yield* sql<{ readonly model: string; readonly card_id: string }>`
                SELECT model, card_id FROM price_versions AS v
                WHERE source = 'feed' AND version_id = (
                  SELECT max(version_id) FROM price_versions
                  WHERE model = v.model AND source = 'feed'
                )
              `).map((row) => [row.model, row.card_id]),
            );
            const changed = snapshot.prices.flatMap((price) => {
              const card = cardOf(
                price.model,
                {
                  input: price.inputPerMillion,
                  output: price.outputPerMillion,
                  cacheRead: price.cacheReadPerMillion,
                  cacheWrite: price.cacheWritePerMillion,
                },
                "feed",
              );
              const held = latest.get(card.model);
              return held === card.id
                ? []
                : [{ card, effectiveFromMs: held === undefined ? 0 : nowMs }];
            });
            yield* insertVersions(changed, nowMs);
          }),
        );
        yield* Ref.set(recordedSnapshot, snapshot.snapshotId);
      }),
    );
  }).pipe(Effect.withSpan("Prices.recordFeed"));

  const recordedPriceAt = Effect.fn("Prices.recordedPriceAt")(function* (
    model: string,
    atMs: number,
  ) {
    const [row] = yield* NodeSqliteClient.readOnly(
      sql<VersionRow>`
        SELECT v.card_id, v.model, v.source, v.effective_from_ms,
          c.input, c.output, c.cache_read, c.cache_write
        FROM price_versions AS v JOIN price_cards AS c ON c.card_id = v.card_id
        WHERE v.model IN ${sql.in([model, Benchmarks.undatedModelOf(model)])}
          AND v.effective_from_ms <= ${atMs}
        ORDER BY (v.source = 'user') DESC, (v.model = ${model}) DESC,
          v.effective_from_ms DESC, v.version_id DESC
        LIMIT 1
      `,
    );
    return row === undefined
      ? undefined
      : {
          card: {
            id: row.card_id,
            model: row.model,
            source: row.source,
            rates: {
              input: row.input,
              output: row.output,
              cacheRead: row.cache_read,
              cacheWrite: row.cache_write,
            },
          },
          effectiveFromMs: row.effective_from_ms,
        };
  });

  const setUserPrice = Effect.fn("Prices.setUserPrice")(function* (input: {
    readonly model: string;
    readonly rates: PriceRates;
    readonly effectiveFromMs: number;
  }) {
    const { model, rates, effectiveFromMs } = yield* decodeUserPrice(input).pipe(
      Effect.mapError(
        (error) =>
          new PricingError({ reason: "invalid", detail: `Invalid price: ${error.message}` }),
      ),
    );
    const nowMs = yield* Clock.currentTimeMillis;
    if (effectiveFromMs < nowMs) {
      return yield* new PricingError({
        reason: "backdated",
        detail: "Prices cannot be backdated.",
      });
    }
    const card = cardOf(model, rates, "user");
    yield* sql.withTransaction(insertVersions([{ card, effectiveFromMs }], nowMs));
    return { card, effectiveFromMs };
  });

  const priceAt = Effect.fn("Prices.priceAt")(function* (model: string, atMs: number) {
    yield* recordFeed;
    return yield* recordedPriceAt(model, atMs);
  });

  return Prices.of({
    priceAt,
    recordedPriceAt,
    setUserPrice,
    status: Effect.all({ snapshot: snapshots.current, checkedAt: feed.checkedAt }).pipe(
      Effect.map(({ snapshot, checkedAt }) => ({
        checkedAtMs: checkedAt ?? null,
        models: snapshot.prices.length,
      })),
    ),
  });
});

export const layer = Layer.effect(Prices, make);
