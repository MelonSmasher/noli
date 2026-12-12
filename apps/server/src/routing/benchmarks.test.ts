// oxlint-disable effecttsgo/node-builtin-import -- the test signs its own synthetic document.
import * as NodeCrypto from "node:crypto";

import { describe, expect, it } from "vite-plus/test";

import { decodeBenchmarkDocument } from "./benchmarks.ts";

const { publicKey, privateKey } = NodeCrypto.generateKeyPairSync("ed25519");
const publicKeyHex = Buffer.from(publicKey.export({ format: "jwk" }).x ?? "", "base64url").toString(
  "hex",
);

const row = (overrides: Record<string, unknown>) => ({
  context: 200000,
  cost: 0.5,
  costTotal: null,
  deprecated: false,
  effort: "high",
  effortLabel: "High",
  effortOrder: 3,
  estimated: false,
  family: "claude-opus-5-5",
  id: "claude-opus-5-5-high",
  inputPrice: null,
  intelligence: 61.25,
  lab: "anthropic",
  labName: "Anthropic",
  name: "Claude Opus 5.5",
  open: false,
  outputPrice: null,
  speed: null,
  time: null,
  tokens: null,
  tokensTotal: null,
  variant: "Claude Opus 5.5",
  ...overrides,
});

const sorted = (value: unknown): unknown =>
  Array.isArray(value)
    ? value.map(sorted)
    : value !== null && typeof value === "object"
      ? Object.fromEntries(
          Object.keys(value)
            .toSorted()
            .map((key) => [key, sorted((value as Record<string, unknown>)[key])]),
        )
      : value;

/** A synthetic document signed the way the publisher signs: sorted keys, signature removed. */
const signed = (models: ReadonlyArray<unknown>, key = privateKey) => {
  const signature = NodeCrypto.sign(null, Buffer.from(JSON.stringify(sorted({ models }))), key);
  return new TextEncoder().encode(
    JSON.stringify({
      models,
      signature: { algorithm: "Ed25519", value: signature.toString("base64") },
    }),
  );
};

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
