#!/usr/bin/env node
// oxlint-disable effecttsgo/node-builtin-import, effecttsgo/global-console, effecttsgo/global-fetch -- Release tooling run before the build, outside any Effect runtime.
/**
 * Bundles the newest publisher-signed benchmark snapshot for a release (port plan §6.5; Noli's
 * `app/scripts/benchmarks/prepare.ts`). Provenance is written last, so a run that stops between
 * the two files leaves a pair the server refuses. Usage: `[--output <dir>]`.
 */
import * as NodeCrypto from "node:crypto";
import * as NodeFSP from "node:fs/promises";
import * as NodePath from "node:path";
import * as NodeTimersPromises from "node:timers/promises";

import {
  BENCHMARK_SOURCE_URL,
  MAX_DOCUMENT_BYTES,
  benchmarkProvenance,
  decodeBenchmarkDocument,
  decodeBundledBenchmarks,
} from "../apps/server/src/routing/benchmarks.ts";

const DEFAULT_OUTPUT = NodePath.join(
  import.meta.dirname,
  "../apps/server/src/routing/benchmarks/bundled",
);

const RETRY_DELAYS_MS = [2_000, 5_000, 15_000, 30_000];

/** The publisher's answer, asked again while the network or its server fails. */
async function askPublisher(): Promise<Response> {
  for (let attempt = 0; ; attempt++) {
    const delay = RETRY_DELAYS_MS[attempt];
    const response = await fetch(BENCHMARK_SOURCE_URL, {
      redirect: "error",
      signal: AbortSignal.timeout(30_000),
      headers: { accept: "application/json" },
    }).catch((error: unknown) => {
      if (delay === undefined) throw error;
      return null;
    });
    const transient = response === null || response.status === 429 || response.status >= 500;
    if (response !== null && (!transient || delay === undefined)) return response;
    await response?.body?.cancel();
    await NodeTimersPromises.setTimeout(delay);
  }
}

async function fetchDocument(): Promise<Uint8Array> {
  const response = await askPublisher();
  if (response.status !== 200 || response.body === null) {
    await response.body?.cancel();
    throw new Error(`the publisher answered ${response.status}`);
  }
  const length = response.headers.get("content-length");
  if (length !== null && !(Number(length) <= MAX_DOCUMENT_BYTES)) {
    await response.body.cancel();
    throw new Error("the document exceeds bounds");
  }
  const chunks: Array<Uint8Array> = [];
  let size = 0;
  for await (const chunk of response.body) {
    size += chunk.byteLength;
    if (size > MAX_DOCUMENT_BYTES) throw new Error("the document exceeds bounds");
    chunks.push(chunk);
  }
  return Buffer.concat(chunks, size);
}

async function writeAtomically(path: string, bytes: Uint8Array | string) {
  const temporary = `${path}.${NodeCrypto.randomUUID()}.tmp`;
  try {
    const file = await NodeFSP.open(temporary, "wx", 0o644);
    try {
      await file.writeFile(bytes);
      await file.sync();
    } finally {
      await file.close();
    }
    await NodeFSP.rename(temporary, path);
  } catch (error) {
    await NodeFSP.rm(temporary, { force: true });
    throw error;
  }
}

async function main(args: ReadonlyArray<string>) {
  if (args.length !== 0 && (args.length !== 2 || args[0] !== "--output")) {
    throw new Error("usage: node scripts/benchmarks-prepare.ts [--output <dir>]");
  }
  const output = args[1] ?? DEFAULT_OUTPUT;
  const models = await fetchDocument();
  const provenance = `${JSON.stringify(benchmarkProvenance(decodeBenchmarkDocument(models)), null, 2)}\n`;
  // The server reads the pair back exactly so; refuse to write one it would refuse.
  decodeBundledBenchmarks(models, new TextEncoder().encode(provenance));
  await NodeFSP.mkdir(output, { recursive: true });
  await writeAtomically(NodePath.join(output, "models.json"), models);
  await writeAtomically(NodePath.join(output, "provenance.json"), provenance);
  console.log(`Bundled benchmark snapshot sha256-${NodeCrypto.hash("sha256", models)}`);
}

main(process.argv.slice(2)).catch((error: unknown) => {
  console.error(
    `Benchmark preparation failed: ${error instanceof Error ? error.message : String(error)}. A release bundles only publisher-signed data.`,
  );
  process.exitCode = 1;
});
