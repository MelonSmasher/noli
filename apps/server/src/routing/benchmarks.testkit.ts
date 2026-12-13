// oxlint-disable effecttsgo/node-builtin-import -- tests sign their own synthetic documents.
import * as NodeCrypto from "node:crypto";

/** A publisher row; `overrides` replace any field or add the optional cache prices. */
export const benchmarkRow = (
  overrides: Record<string, unknown> & {
    readonly cacheReadPrice?: number | null;
    readonly cacheWritePrice?: number | null;
  },
) => ({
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

/** A key pair standing in for the publisher's, and documents signed the way it signs. */
export const makeBenchmarkSigner = () => {
  const { publicKey, privateKey } = NodeCrypto.generateKeyPairSync("ed25519");
  const publicKeyHex = Buffer.from(
    publicKey.export({ format: "jwk" }).x ?? "",
    "base64url",
  ).toString("hex");
  /** Sorted keys, signature removed; `key` signs as someone else. */
  const signed = (models: ReadonlyArray<unknown>, key = privateKey) => {
    const signature = NodeCrypto.sign(null, Buffer.from(JSON.stringify(sorted({ models }))), key);
    return new TextEncoder().encode(
      JSON.stringify({
        models,
        signature: { algorithm: "Ed25519", value: signature.toString("base64") },
      }),
    );
  };
  return { publicKeyHex, signed };
};
