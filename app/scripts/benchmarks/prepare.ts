import { createHash, createPublicKey, verify, type KeyObject } from "node:crypto";
import { mkdir, open, readFile, rename, lstat, unlink } from "node:fs/promises";
import { dirname, resolve } from "node:path";

/** Trusted signed-document contract, not data-supplied verification metadata. */
export const FEED_URL = "https://raw.githubusercontent.com/MelonSmasher/model-data/refs/heads/main/models.json";
export const PUBLIC_KEY_PEM = "-----BEGIN PUBLIC KEY-----\nMCowBQYDK2VwAyEAvAuqMb8D2Eb1e9z4gJ8UEyyjek42gIMOL097FoBynOw=\n-----END PUBLIC KEY-----\n";
export const PUBLIC_KEY_HEX = "bc0baa31bf03d846f57bdcf8809f14132ca37a4e3680830e2f4f7b1680729cec";
export const MAX_BYTES = 2 * 1024 * 1024;
const MAX_RECORDS = 2048;
const trustedKey = createPublicKey(PUBLIC_KEY_PEM);
type ObjectValue = Record<string, unknown>;
export type Fetcher = (input: string | URL, init: RequestInit) => Promise<Response>;
export interface Provenance {
  version: 1; source_url: string; sha256: string; snapshot_id: string;
  public_key_sha256: string; signature_algorithm: "Ed25519";
  canonicalization: "js-sorted-keys-v1"; published_ms: null; records: number;
}
function object(value: unknown): ObjectValue {
  if (value === null || typeof value !== "object" || Array.isArray(value)) throw new Error("Expected model-data object");
  return value as ObjectValue;
}
function exactKeys(value: ObjectValue, keys: string[]) {
  if (Object.keys(value).length !== keys.length || keys.some(key => !Object.hasOwn(value, key))) throw new Error("Unsupported model-data schema");
}
function identifier(value: unknown, max = 256): value is string {
  return typeof value === "string" && value.length > 0 && value.length <= max && /^[A-Za-z0-9_.:/-]+$/.test(value);
}
function text(value: unknown, max: number): value is string {
  return typeof value === "string" && value.length > 0 && Buffer.byteLength(value) <= max && !/[\u0000-\u001f\u007f-\u009f]/.test(value);
}
function canonical(value: unknown): unknown {
  if (Array.isArray(value)) return value.map(canonical);
  if (value !== null && typeof value === "object") return Object.fromEntries(Object.keys(value).sort().map(key => [key, canonical((value as ObjectValue)[key])]));
  return value;
}
export function signaturePayload(document: ObjectValue): Buffer {
  const { signature: _, ...payload } = document;
  return Buffer.from(JSON.stringify(canonical(payload)), "utf8");
}

/** Duplicate keys fail closed, including keys escaped to equivalent spellings.
 * JSON.parse alone silently overwrites them, so token structure is checked first.
 */
function parseUnique(text: string): unknown {
  let position = 0;
  const whitespace = () => { while (/\s/.test(text[position] ?? "") && position < text.length) position++; };
  const string = (): string => {
    const start = position++;
    while (position < text.length) {
      if (text[position] === "\\") { position += 2; continue; }
      if (text[position++] === '"') return JSON.parse(text.slice(start, position));
    }
    throw new Error("Invalid model-data JSON string");
  };
  const value = (depth: number) => {
    if (depth > 128) throw new Error("Model-data JSON depth exceeds bounds");
    whitespace();
    if (text[position] === "{") {
      position++; whitespace(); const keys = new Set<string>();
      if (text[position] === "}") { position++; return; }
      for (;;) {
        if (text[position] !== '"') throw new Error("Invalid model-data JSON object");
        const key = string(); if (keys.has(key)) throw new Error("Duplicate model-data JSON key"); keys.add(key);
        whitespace(); if (text[position++] !== ":") throw new Error("Invalid model-data JSON property");
        value(depth + 1); whitespace(); const delimiter = text[position++];
        if (delimiter === "}") return;
        if (delimiter !== ",") throw new Error("Invalid model-data JSON object"); whitespace();
      }
    }
    if (text[position] === "[") {
      position++; whitespace(); if (text[position] === "]") { position++; return; }
      for (;;) { value(depth + 1); whitespace(); const delimiter = text[position++]; if (delimiter === "]") return; if (delimiter !== ",") throw new Error("Invalid model-data JSON array"); }
    }
    if (text[position] === '"') { string(); return; }
    const token = /^(?:true|false|null|-?(?:0|[1-9][0-9]*)(?:\.[0-9]+)?(?:[eE][+-]?[0-9]+)?)/.exec(text.slice(position));
    if (!token) throw new Error("Invalid model-data JSON value"); position += token[0].length;
  };
  value(0); whitespace(); if (position !== text.length) throw new Error("Invalid trailing model-data JSON");
  return JSON.parse(text);
}

export function validateDocument(value: unknown): ObjectValue {
  const document = object(value); exactKeys(document, ["models", "signature"]);
  if (!Array.isArray(document.models) || document.models.length < 1 || document.models.length > MAX_RECORDS) throw new Error("Model-data models are empty or exceed bounds");
  const ids = new Set<string>();
  for (const value of document.models) {
    const row = object(value);
    if (!identifier(row.id) || ids.has(row.id)) throw new Error("Invalid or duplicate model-data id"); ids.add(row.id);
    for (const field of ["family", "lab"]) if (!identifier(row[field], field === "lab" ? 128 : 256)) throw new Error("Invalid dataset identity");
    for (const [field, max] of [["name", 512], ["variant", 512], ["labName", 256], ["effort", 64], ["effortLabel", 128]] as const) if (!text(row[field], max)) throw new Error("Invalid model-data label");
    for (const flag of ["estimated", "deprecated", "open"]) if (typeof row[flag] !== "boolean") throw new Error("Invalid model-data flags");
    for (const [field, max] of [["effortOrder", 1000], ["intelligence", 1000], ["cost", 1e6], ["costTotal", 1e12], ["tokens", 1e12], ["tokensTotal", 1e15], ["speed", 1e9], ["time", 1e12], ["inputPrice", 1e9], ["outputPrice", 1e9], ["context", 1e12]] as const) {
      const metric = row[field];
      if ((metric === null && field !== "effortOrder")) continue;
      if (typeof metric !== "number" || !Number.isFinite(metric) || metric < 0 || metric > max) throw new Error("Invalid or missing model-data metric");
    }
  }
  return document;
}

export function verifyBytes(bytes: Uint8Array, key: KeyObject = trustedKey): ObjectValue {
  if (bytes.byteLength > MAX_BYTES) throw new Error("Model-data document exceeds bounds");
  const document = validateDocument(parseUnique(new TextDecoder("utf-8", { fatal: true }).decode(bytes)));
  const signature = object(document.signature); exactKeys(signature, ["algorithm", "value"]);
  if (key.asymmetricKeyType !== "ed25519" || signature.algorithm !== "Ed25519" || typeof signature.value !== "string"
    || !/^[A-Za-z0-9+/]{86}==$/.test(signature.value)) throw new Error("Invalid publisher signature");
  const decoded = Buffer.from(signature.value, "base64");
  if (decoded.toString("base64") !== signature.value || !verify(null, signaturePayload(document), key, decoded)) throw new Error("Publisher signature verification failed");
  return document;
}

function endpoint(input: string): URL {
  const url = new URL(input);
  if ((url.protocol !== "https:" && !(url.protocol === "http:" && (url.hostname === "127.0.0.1" || url.hostname === "[::1]")))
    || url.username || url.password || url.search || url.hash || url.href.length > 2048) throw new Error("Benchmark endpoint must be HTTPS or numeric loopback HTTP without credentials");
  return url;
}
export async function acquire(options: { input?: string; sha256?: string; url?: string }, fetcher: Fetcher = fetch): Promise<{ bytes: Uint8Array; provenance: Provenance }> {
  const url = endpoint(options.url ?? FEED_URL);
  let bytes: Uint8Array;
  if (options.input) {
    if (!options.sha256 || !/^[a-f0-9]{64}$/.test(options.sha256)) throw new Error("Pinned offline input requires exact SHA-256");
    const metadata = await lstat(options.input);
    if (!metadata.isFile() || metadata.size > MAX_BYTES) throw new Error("Offline model-data input must be a bounded regular file");
    bytes = await readFile(options.input);
  } else {
    if (options.sha256 && !/^[a-f0-9]{64}$/.test(options.sha256)) throw new Error("Invalid pinned SHA-256");
    let response: Response;
    try { response = await fetcher(url, { redirect: "error", signal: AbortSignal.timeout(30_000), headers: { accept: "application/json" } }); }
    catch { throw new Error("Release benchmark acquisition failed; provide an explicit verified pinned offline input"); }
    if (response.status !== 200 || !response.body) { await response.body?.cancel().catch(() => {}); throw new Error("Release benchmark acquisition returned an unsuccessful status"); }
    const length = response.headers.get("content-length");
    if (length !== null && (!/^\d+$/.test(length) || Number(length) > MAX_BYTES)) { await response.body.cancel(); throw new Error("Model-data response exceeds bounds"); }
    const reader = response.body.getReader(); const chunks: Uint8Array[] = []; let size = 0;
    try {
      for (;;) { const { value, done } = await reader.read(); if (done) break; size += value.byteLength; if (size > MAX_BYTES) throw new Error("Model-data response exceeds bounds"); chunks.push(value); }
    } finally { await reader.cancel().catch(() => {}); reader.releaseLock(); }
    bytes = Buffer.concat(chunks, size);
  }
  const digest = createHash("sha256").update(bytes).digest("hex");
  if (options.sha256 && options.sha256 !== digest) throw new Error("Pinned model-data SHA-256 mismatch");
  const document = verifyBytes(bytes);
  return { bytes, provenance: { version: 1, source_url: url.href, sha256: digest, snapshot_id: `sha256-${digest}`,
    public_key_sha256: createHash("sha256").update(Buffer.from(PUBLIC_KEY_HEX, "hex")).digest("hex"), signature_algorithm: "Ed25519",
    canonicalization: "js-sorted-keys-v1", published_ms: null, records: (document.models as unknown[]).length } };
}
async function atomic(path: string, bytes: Uint8Array | string) {
  await mkdir(dirname(path), { recursive: true });
  const temporary = `${path}.${crypto.randomUUID()}.tmp`;
  try {
    const file = await open(temporary, "wx", 0o644);
    try { await file.writeFile(bytes); await file.sync(); } finally { await file.close(); }
    await rename(temporary, path);
  } catch (error) { await unlink(temporary).catch(() => {}); throw error; }
}
export async function prepare(output: string, options: { input?: string; sha256?: string; url?: string }, fetcher: Fetcher = fetch): Promise<Provenance> {
  const artifact = await acquire(options, fetcher);
  // Immutable content-addressed bytes can be reused by every release target.
  const contentPath = resolve(output, `${artifact.provenance.sha256}.models.json`);
  let existing: Uint8Array | undefined;
  try { existing = await readFile(contentPath); }
  catch (error) { if ((error as NodeJS.ErrnoException).code !== "ENOENT") throw error; }
  if (existing) {
    if (createHash("sha256").update(existing).digest("hex") !== artifact.provenance.sha256) throw new Error("Immutable benchmark artifact is corrupt; refusing replacement");
  } else { await atomic(contentPath, artifact.bytes); }
  await atomic(resolve(output, "models.json"), artifact.bytes);
  // Manifest is the final commit marker; consumers recheck its exact digest.
  await atomic(resolve(output, "provenance.json"), `${JSON.stringify(artifact.provenance, null, 2)}\n`);
  return artifact.provenance;
}
export async function main(args = process.argv.slice(2)) {
  const options: { input?: string; sha256?: string; url?: string } = {}; let output: string | undefined;
  for (let i = 0; i < args.length; i += 2) {
    const argument = args[i], value = args[i + 1];
    if (!value || value.startsWith("--")) throw new Error("prepare requires --output and optional --input/--sha256/--url values");
    if (argument === "--output") output = value;
    else if (argument === "--input") options.input = value;
    else if (argument === "--sha256") options.sha256 = value;
    else if (argument === "--url") options.url = value;
    else throw new Error("Unknown benchmark preparation option");
  }
  if (!output) throw new Error("Benchmark preparation requires --output artifact directory");
  const provenance = await prepare(output, options);
  console.log(`Verified benchmark artifact ${provenance.sha256} (${provenance.records} original records)`);
}
if (import.meta.main) main().catch(() => {
  // File/network exceptions may echo paths or endpoint credentials. Report only
  // static, actionable acquisition failure text; never upstream error bodies.
  console.error("Verified benchmark preparation failed: require bounded publisher-signed data; for offline builds supply --input <models.json> --sha256 <exact digest>. No unverified release fallback is permitted.");
  process.exitCode = 1;
});
