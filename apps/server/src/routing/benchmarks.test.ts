// oxlint-disable effecttsgo/node-builtin-import -- the test signs its own synthetic document.
import * as NodeCrypto from "node:crypto";

import { describe, expect, it } from "vite-plus/test";

import { decodeBenchmarkDocument } from "./benchmarks.ts";
import { benchmarkRow as row, makeBenchmarkSigner } from "./benchmarks.testkit.ts";

const { publicKeyHex, signed } = makeBenchmarkSigner();

describe("decodeBenchmarkDocument", () => {
  it("refuses a document another key signed, or one with duplicate ids", () => {
    const other = NodeCrypto.generateKeyPairSync("ed25519").privateKey;
    expect(() => decodeBenchmarkDocument(signed([row({})], other), publicKeyHex)).toThrow(
      "benchmark signature verification failed",
    );
    expect(() => decodeBenchmarkDocument(signed([row({}), row({})]), publicKeyHex)).toThrow(
      "benchmark duplicates or invalidates an id",
    );
  });

  it("reads cache prices when present and leaves a model out when its rows disagree on any rate", () => {
    const priced = { inputPrice: 5, outputPrice: 25 };
    const { prices } = decodeBenchmarkDocument(
      signed([
        row({ ...priced, cacheReadPrice: 0.5, cacheWritePrice: 6.25 }),
        row({
          ...priced,
          id: "claude-opus-5-5-low",
          effort: "low",
          cacheReadPrice: 0.5,
          cacheWritePrice: 6.25,
        }),
        row({
          ...priced,
          id: "claude-haiku-5-5-high",
          family: "claude-haiku-5-5",
          cacheReadPrice: null,
        }),
        row({
          ...priced,
          id: "claude-sonnet-5-5-high",
          family: "claude-sonnet-5-5",
          cacheReadPrice: 0.3,
        }),
        row({
          ...priced,
          id: "claude-sonnet-5-5-low",
          family: "claude-sonnet-5-5",
          effort: "low",
          cacheReadPrice: 0.4,
        }),
      ]),
      publicKeyHex,
    );
    const rates = (cacheReadPerMillion: number | null, cacheWritePerMillion: number | null) => ({
      inputPerMillion: 5,
      outputPerMillion: 25,
      cacheReadPerMillion,
      cacheWritePerMillion,
    });
    expect(prices).toEqual([
      { model: "claude-haiku-5-5", ...rates(null, null) },
      { model: "claude-haiku-5.5", ...rates(null, null) },
      { model: "claude-opus-5-5", ...rates(0.5, 6.25) },
      { model: "claude-opus-5.5", ...rates(0.5, 6.25) },
    ]);
    expect(() =>
      decodeBenchmarkDocument(signed([row({ ...priced, cacheWritePrice: -1 })]), publicKeyHex),
    ).toThrow("benchmark metric cacheWritePrice is missing or out of bounds");
  });
});
