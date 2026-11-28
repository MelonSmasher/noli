import { expect, test } from "bun:test";
import { createHash, generateKeyPairSync, sign } from "node:crypto";
import { mkdtemp, readFile, rm, writeFile } from "node:fs/promises";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { acquire, FEED_URL, MAX_BYTES, prepare, signaturePayload, verifyBytes } from "./prepare";

const bundlePath = new URL("../../../crates/noli-gateway/src/benchmarks/bundled/models.json", import.meta.url);
const bundle = new Uint8Array(await readFile(bundlePath));
const digest = createHash("sha256").update(bundle).digest("hex");
const model = {
  id: "gpt-6-1-sol-medium", family: "gpt-6-1-sol", lab: "openai", labName: "OpenAI", name: "GPT 6.1 Sol", variant: "GPT 6.1 Sol (medium)",
  effort: "medium", effortLabel: "Medium", effortOrder: 30, estimated: false, deprecated: false, open: false,
  intelligence: 62.9, cost: 0.123456, costTotal: 123.456, tokens: null, tokensTotal: null, speed: null, time: null,
  inputPrice: 2, outputPrice: 10, context: 272000,
};
function fixture(row: unknown = model) {
  const { publicKey, privateKey } = generateKeyPairSync("ed25519");
  const document: { models: unknown[]; signature: { algorithm: string; value: string } } = { models: [row], signature: { algorithm: "Ed25519", value: "" } };
  document.signature.value = sign(null, signaturePayload(document), privateKey).toString("base64");
  return { publicKey, document, bytes: Buffer.from(JSON.stringify(document)) };
}

test("real public bundle verifies independent publisher key and retains original 696 rows", () => {
  const document = verifyBytes(bundle);
  expect((document.models as unknown[]).length).toBe(696);
  expect(Object.keys(document).sort()).toEqual(["models", "signature"]);
  const tampered = Buffer.from(bundle); tampered[tampered.indexOf("32768")] = "4".charCodeAt(0);
  expect(() => verifyBytes(tampered)).toThrow("verification failed");
  expect(() => verifyBytes(bundle, generateKeyPairSync("ed25519").publicKey)).toThrow("verification failed");
});

test("canonical signature preserves array order and ECMAScript key/number spelling", () => {
  const row = { ...model, unknown: { "10": 1, "2": 2, "😀": 1e-7, "\ue000": 1e21 }, precise: 0.13972397093498629 };
  const { document, bytes, publicKey } = fixture(row);
  expect(() => verifyBytes(bytes, publicKey)).not.toThrow();
  const reordered = { signature: document.signature, models: [{ ...row, name: row.name }] };
  expect(() => verifyBytes(Buffer.from(JSON.stringify(reordered, null, 2)), publicKey)).not.toThrow();
  expect(signaturePayload(document).toString()).toContain('"2":2,"10":1');
  document.models[0] = { ...row, cost: 0.1 };
  expect(() => verifyBytes(Buffer.from(JSON.stringify(document)), publicKey)).toThrow("verification failed");
});

test("malformed duplicate missing metrics and unsupported envelopes fail closed", () => {
  for (const change of [{ cost: "1" }, { cost: -1 }, { intelligence: 1001 }, { context: -1 }, { estimated: 0 }, { effortOrder: null }]) {
    const { bytes, publicKey } = fixture({ ...model, ...change }); expect(() => verifyBytes(bytes, publicKey)).toThrow();
  }
  const row: Record<string, unknown> = { ...model }; delete row.cost;
  const missing = fixture(row); expect(() => verifyBytes(missing.bytes, missing.publicKey)).toThrow("metric");
  const valid = fixture();
  const duplicate = valid.bytes.toString().replace('"cost":', '"cost":0,"cost":');
  expect(() => verifyBytes(Buffer.from(duplicate), valid.publicKey)).toThrow("Duplicate");
  const escapedDuplicate = valid.bytes.toString().replace('"cost":', '"\\u0063ost":0,"cost":');
  expect(() => verifyBytes(Buffer.from(escapedDuplicate), valid.publicKey)).toThrow("Duplicate");
  expect(() => verifyBytes(Buffer.from(JSON.stringify({ ...valid.document, published_ms: 123 })), valid.publicKey)).toThrow("schema");
  expect(() => verifyBytes(Buffer.alloc(MAX_BYTES + 1))).toThrow("bounds");
  expect(() => verifyBytes(Buffer.from(JSON.stringify({ payload: "", signature: "" })), valid.publicKey)).toThrow("schema");
});

test("null estimated deprecated and unknown metadata survive inspection without fabrication", () => {
  for (const change of [{ cost: null }, { intelligence: null }, { estimated: true }, { deprecated: true }, { effort: "default" }, { effort: "max" }, { unknownField: { value: 42 } }]) {
    const { bytes, publicKey } = fixture({ ...model, ...change });
    const parsed = verifyBytes(bytes, publicKey);
    expect((parsed.models as unknown[])[0]).toEqual({ ...model, ...change });
  }
});

test("build acquisition verifies bounded public response with no credentials", async () => {
  let requested: string | undefined; let init: RequestInit | undefined;
  const artifact = await acquire({}, async (input, options) => { requested = String(input); init = options; return new Response(bundle); });
  expect(requested).toBe(FEED_URL); expect(init?.redirect).toBe("error"); expect(init?.headers).toEqual({ accept: "application/json" });
  expect(artifact.provenance.sha256).toBe(digest); expect(artifact.provenance.snapshot_id).toBe(`sha256-${digest}`); expect(artifact.provenance.published_ms).toBeNull();
  for (const url of ["http://example.com/models.json", "http://localhost/models.json", "https://user:secret@example.com/models.json", "https://example.com/models.json?token=x"]) {
    await expect(acquire({ url }, async () => { throw new Error("must not fetch"); })).rejects.toThrow("endpoint");
  }
  await expect(acquire({}, async () => new Response(null, { status: 304 }))).rejects.toThrow("unsuccessful");
  await expect(acquire({}, async () => new Response(bundle, { headers: { "content-length": String(MAX_BYTES + 1) } }))).rejects.toThrow("bounds");
  await expect(acquire({}, async () => new Response(new Uint8Array(MAX_BYTES + 1)))).rejects.toThrow("bounds");
  await expect(acquire({}, async () => { throw new Error("offline"); })).rejects.toThrow("explicit verified pinned offline input");
});

test("verified pinned offline build is deterministic and tampered acquisition retains artifact", async () => {
  const root = await mkdtemp(join(tmpdir(), "noli-benchmarks-"));
  try {
    const input = join(root, "input.json"); const output = join(root, "artifact"); await writeFile(input, bundle);
    const neverFetch = async () => { throw new Error("offline input must not fetch"); };
    const provenance = await prepare(output, { input, sha256: digest }, neverFetch);
    expect(provenance.sha256).toBe(digest); expect(await readFile(join(output, "models.json"))).toEqual(Buffer.from(bundle));
    expect(await readFile(join(output, `${digest}.models.json`))).toEqual(Buffer.from(bundle));
    const firstManifest = await readFile(join(output, "provenance.json"));
    await prepare(output, { input, sha256: digest }, neverFetch);
    expect(await readFile(join(output, "provenance.json"))).toEqual(firstManifest);
    await expect(acquire({ input }, neverFetch)).rejects.toThrow("requires exact SHA-256");
    await expect(acquire({ input, sha256: "0".repeat(64) }, neverFetch)).rejects.toThrow("mismatch");
    const tampered = Buffer.from(bundle); tampered[tampered.indexOf("32768")] = "4".charCodeAt(0); await writeFile(input, tampered);
    const tamperedDigest = createHash("sha256").update(tampered).digest("hex");
    await expect(prepare(output, { input, sha256: tamperedDigest }, neverFetch)).rejects.toThrow("verification failed");
    expect(await readFile(join(output, "models.json"))).toEqual(Buffer.from(bundle)); expect(await readFile(join(output, "provenance.json"))).toEqual(firstManifest);
    await writeFile(join(output, `${digest}.models.json`), "corrupt immutable input");
    await writeFile(input, bundle);
    await expect(prepare(output, { input, sha256: digest }, neverFetch)).rejects.toThrow("Immutable benchmark artifact is corrupt");
    expect(await readFile(join(output, "provenance.json"))).toEqual(firstManifest);
  } finally { await rm(root, { recursive: true, force: true }); }
});
