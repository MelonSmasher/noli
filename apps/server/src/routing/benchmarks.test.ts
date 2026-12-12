// oxlint-disable effecttsgo/node-builtin-import -- the test signs its own synthetic document.
import * as NodeCrypto from "node:crypto";

import { describe, expect, it } from "vite-plus/test";

import { decodeBenchmarkDocument } from "./benchmarks.ts";
import { benchmarkRow as row, makeBenchmarkSigner } from "./benchmarks.testkit.ts";

const { publicKeyHex, signed } = makeBenchmarkSigner();

describe("decodeBenchmarkDocument", () => {
  it("keeps exact measured first-party pairs and says why the rest are out", () => {
    const snapshot = decodeBenchmarkDocument(
      signed([
        row({}),
        row({ id: "gpt-6-1-terra-none", family: "gpt-6-1-terra", lab: "openai", effort: "none" }),
        row({ id: "estimated", estimated: true }),
        row({ id: "max", effort: "max" }),
        row({ id: "other-lab", lab: "someone" }),
        row({ id: "unmeasured", cost: null }),
      ]),
      publicKeyHex,
    );
    expect(snapshot.records).toEqual([
      {
        id: "claude-opus-5-5-high",
        family: "anthropic",
        upstreamModels: ["claude-opus-5-5", "claude-opus-5.5"],
        effort: "high",
        intelligenceMilli: 61_250,
        costPerTaskMicros: 500_000,
        estimated: false,
        deprecated: false,
      },
      expect.objectContaining({
        id: "gpt-6-1-terra-none",
        family: "openai",
        upstreamModels: ["gpt-6-1-terra", "gpt-6.1-terra"],
        effort: null,
      }),
    ]);
    expect(snapshot.exclusions).toEqual([
      { id: "estimated", reason: "estimated_measurement" },
      { id: "max", reason: "unsupported_or_ambiguous_effort" },
      { id: "other-lab", reason: "unmapped_exact_identity" },
      { id: "unmeasured", reason: "missing_measurement" },
    ]);
    expect(snapshot.snapshotId).toMatch(/^sha256-[0-9a-f]{64}$/u);
  });

  it("refuses a document another key signed, or one with duplicate ids", () => {
    const other = NodeCrypto.generateKeyPairSync("ed25519").privateKey;
    expect(() => decodeBenchmarkDocument(signed([row({})], other), publicKeyHex)).toThrow(
      "benchmark signature verification failed",
    );
    expect(() => decodeBenchmarkDocument(signed([row({}), row({})]), publicKeyHex)).toThrow(
      "benchmark duplicates or invalidates an id",
    );
  });
});
