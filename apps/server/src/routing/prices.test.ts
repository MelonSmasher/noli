// oxlint-disable effecttsgo/node-builtin-import -- the saved feed copy lives in a temporary state directory.
import * as NodeFS from "node:fs";
import * as NodeOS from "node:os";
import * as NodePath from "node:path";

import * as NodeServices from "@effect/platform-node/NodeServices";
import { afterEach, describe, expect, it } from "@effect/vitest";
import * as Effect from "effect/Effect";
import * as Layer from "effect/Layer";
import * as TestClock from "effect/testing/TestClock";

import * as ServerConfig from "../config.ts";
import * as FleetDatabase from "../fleet/FleetDatabase.ts";
import * as BenchmarkFeed from "./BenchmarkFeed.ts";
import * as Benchmarks from "./benchmarks.ts";
import { benchmarkRow, makeBenchmarkSigner } from "./benchmarks.testkit.ts";
import * as Prices from "./prices.ts";

const { publicKeyHex, signed } = makeBenchmarkSigner();
const MODEL = "claude-opus-5-5";
const firstDocument = signed([
  benchmarkRow({ inputPrice: 5, outputPrice: 25 }),
  benchmarkRow({
    id: "claude-haiku-5-5-high",
    family: "claude-haiku-5-5",
    inputPrice: null,
    outputPrice: 5,
  }),
  benchmarkRow({ id: "gpt-6-1-terra-high", family: "gpt-6-1-terra", lab: "openai", inputPrice: 2 }),
  benchmarkRow({
    id: "gpt-6-1-terra-low",
    family: "gpt-6-1-terra",
    lab: "openai",
    effort: "low",
    inputPrice: 3,
  }),
]);

const baseDirs: Array<string> = [];
afterEach(() => {
  for (const dir of baseDirs.splice(0)) NodeFS.rmSync(dir, { recursive: true, force: true });
});

const layerPrices = () => {
  const baseDir = NodeFS.mkdtempSync(NodePath.join(NodeOS.tmpdir(), "noli-prices-"));
  baseDirs.push(baseDir);
  const provenance = Benchmarks.benchmarkProvenance(
    Benchmarks.decodeBenchmarkDocument(firstDocument, publicKeyHex),
    publicKeyHex,
  );
  return Prices.layer.pipe(
    Layer.provideMerge(
      Layer.effectContext(
        BenchmarkFeed.make({
          publicKeyHex,
          bundled: Effect.succeed({
            models: firstDocument,
            provenance: new TextEncoder().encode(JSON.stringify(provenance)),
          }),
        }),
      ),
    ),
    Layer.provideMerge(FleetDatabase.layerMemory),
    Layer.provideMerge(ServerConfig.layerTest(baseDir, baseDir)),
    Layer.provideMerge(NodeServices.layer),
  );
};

const rates = (input: number, output: number) => ({
  input,
  output,
  cacheRead: null,
  cacheWrite: null,
});

const tokens = { input: 1_000, output: 100, cacheRead: 0, cacheWrite: 0 };

describe("Prices", () => {
  it.effect("a user price wins from its effective time; earlier times keep the feed price", () =>
    Effect.gen(function* () {
      yield* TestClock.setTime(1_000);
      const prices = yield* Prices.Prices;
      const user = yield* prices.setUserPrice({
        model: MODEL,
        rates: { input: 3, output: 15, cacheRead: 0.3, cacheWrite: 3.75 },
        effectiveFromMs: 2_000,
      });

      const before = yield* prices.priceAt(MODEL, 1_999);
      expect(before?.card).toMatchObject({ source: "feed", rates: rates(5, 25) });
      expect(Prices.costOf(before, tokens)).toEqual({
        status: "known",
        costMicros: 1_000 * 5 + 100 * 25,
        cardId: before?.card.id,
      });
      expect(yield* prices.priceAt(MODEL, 2_000)).toEqual(user);
      expect((yield* prices.priceAt(MODEL, 50_000))?.card.source).toBe("user");
      expect((yield* prices.priceAt("claude-opus-5.5", 1_000))?.card.rates).toEqual(rates(5, 25));
    }).pipe(Effect.provide(layerPrices())),
  );

  it.effect("refuses a backdated user price and keeps the feed price in force", () =>
    Effect.gen(function* () {
      yield* TestClock.setTime(10_000);
      const prices = yield* Prices.Prices;
      const refused = yield* Effect.flip(
        prices.setUserPrice({ model: MODEL, rates: rates(1, 1), effectiveFromMs: 9_999 }),
      );
      expect(refused.reason).toBe("backdated");
      expect((yield* prices.priceAt(MODEL, 10_000))?.card.source).toBe("feed");
    }).pipe(Effect.provide(layerPrices())),
  );

  it.effect("a recorded-only lookup never writes; the feed is recorded by priceAt", () =>
    Effect.gen(function* () {
      yield* TestClock.setTime(1_000);
      const prices = yield* Prices.Prices;
      const { sql } = yield* FleetDatabase.FleetDatabase;
      expect(yield* prices.recordedPriceAt(MODEL, 1_000)).toBeUndefined();
      expect(yield* sql`SELECT count(*) AS n FROM price_versions`).toEqual([{ n: 0 }]);
      const recorded = yield* prices.priceAt(MODEL, 1_000);
      expect(recorded?.card.source).toBe("feed");
      expect(yield* prices.recordedPriceAt(MODEL, 1_000)).toEqual(recorded);
    }).pipe(Effect.provide(layerPrices())),
  );

  it.effect("prices a dated slug at its model's card, but not a long-context one", () =>
    Effect.gen(function* () {
      yield* TestClock.setTime(1_000);
      const prices = yield* Prices.Prices;
      const feed = yield* prices.priceAt(MODEL, 1_000);
      expect(yield* prices.priceAt(`${MODEL}-20261101`, 1_000)).toEqual(feed);
      expect(yield* prices.priceAt(`${MODEL}[1m]`, 1_000)).toBeUndefined();
    }).pipe(Effect.provide(layerPrices())),
  );

  it.effect("an unknown input or output price, or a disputed one, leaves the cost unknown", () =>
    Effect.gen(function* () {
      yield* TestClock.setTime(1_000);
      const prices = yield* Prices.Prices;
      const noInput = yield* prices.priceAt("claude-haiku-5-5", 1_000);
      expect(noInput?.card.rates).toEqual({
        input: null,
        output: 5,
        cacheRead: null,
        cacheWrite: null,
      });
      expect(Prices.costOf(noInput, tokens)).toEqual({
        status: "unknown",
        costMicros: null,
        cardId: noInput?.card.id,
      });

      yield* prices.setUserPrice({
        model: "claude-custom",
        rates: { input: 1, output: null, cacheRead: null, cacheWrite: null },
        effectiveFromMs: 1_000,
      });
      expect(
        Prices.costOf(yield* prices.priceAt("claude-custom", 1_000), tokens).costMicros,
      ).toBeNull();

      // Two efforts of one model publish different prices: neither is trusted.
      expect(yield* prices.priceAt("gpt-6-1-terra", 1_000)).toBeUndefined();
      expect(Prices.costOf(undefined, tokens).status).toBe("unknown");
    }).pipe(Effect.provide(layerPrices())),
  );

  it.effect("cache tokens without a published rate make the cost partial, never zero", () =>
    Effect.gen(function* () {
      yield* TestClock.setTime(1_000);
      const prices = yield* Prices.Prices;
      const feed = yield* prices.priceAt(MODEL, 1_000);
      const withCache = { ...tokens, cacheRead: 50_000, cacheWrite: 2_000 };
      expect(Prices.costOf(feed, withCache)).toEqual({
        status: "partial",
        costMicros: 1_000 * 5 + 100 * 25,
        cardId: feed?.card.id,
      });

      const user = yield* prices.setUserPrice({
        model: MODEL,
        rates: { input: 5, output: 25, cacheRead: 0.5, cacheWrite: 6.25 },
        effectiveFromMs: 1_000,
      });
      expect(Prices.costOf(user, withCache)).toEqual({
        status: "known",
        costMicros: 1_000 * 5 + 100 * 25 + 50_000 * 0.5 + 2_000 * 6.25,
        cardId: user.card.id,
      });
    }).pipe(Effect.provide(layerPrices())),
  );

  it.effect("a feed card carries the feed's cache rates, so cache tokens price as known", () =>
    Effect.gen(function* () {
      yield* TestClock.setTime(1_000);
      const prices = yield* Prices.Prices;
      const feed = yield* BenchmarkFeed.BenchmarkFeed;
      const original = yield* prices.priceAt(MODEL, 1_000);

      yield* TestClock.setTime(2_000);
      yield* feed.adopt(
        signed([
          benchmarkRow({
            inputPrice: 5,
            outputPrice: 25,
            cacheReadPrice: 0.5,
            cacheWritePrice: 6.25,
          }),
        ]),
      );
      const cached = yield* prices.priceAt(MODEL, 2_000);
      expect(cached?.card).toMatchObject({
        source: "feed",
        rates: { input: 5, output: 25, cacheRead: 0.5, cacheWrite: 6.25 },
      });
      expect(Prices.costOf(cached, { ...tokens, cacheRead: 50_000, cacheWrite: 2_000 })).toEqual({
        status: "known",
        costMicros: 1_000 * 5 + 100 * 25 + 50_000 * 0.5 + 2_000 * 6.25,
        cardId: cached?.card.id,
      });
      // New rates are a new card; earlier usage keeps the card it was priced with.
      expect(cached?.card.id).not.toBe(original?.card.id);
      expect(yield* prices.priceAt(MODEL, 1_999)).toEqual(original);
    }).pipe(Effect.provide(layerPrices())),
  );

  it.effect("a forged document is refused and the last good prices stay in force", () =>
    Effect.gen(function* () {
      yield* TestClock.setTime(1_000);
      const prices = yield* Prices.Prices;
      const feed = yield* BenchmarkFeed.BenchmarkFeed;
      const original = yield* prices.priceAt(MODEL, 1_000);

      const forged = makeBenchmarkSigner().signed([
        benchmarkRow({ inputPrice: 0, outputPrice: 0 }),
      ]);
      const refused = yield* Effect.flip(feed.adopt(forged));
      expect(refused.detail).toBe("benchmark signature verification failed");
      expect(yield* prices.priceAt(MODEL, 5_000)).toEqual(original);

      yield* TestClock.setTime(5_000);
      yield* feed.adopt(signed([benchmarkRow({ inputPrice: 4, outputPrice: 20 })]));
      expect((yield* prices.priceAt(MODEL, 5_000))?.card.rates).toEqual(rates(4, 20));
      expect(yield* prices.priceAt(MODEL, 4_999)).toEqual(original);
      expect((yield* prices.status).models).toBe(2);
    }).pipe(Effect.provide(layerPrices())),
  );
});
