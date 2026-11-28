#!/usr/bin/env bun
// Builds an explicitly separate qualification app from local renderer/shell.
// Helpers and the default server come from the named downloaded package.
// --server-qualification explicitly builds a gated server and records both hashes.
import { copyFile, cp, mkdir, readdir, writeFile } from "node:fs/promises";
import { createReadStream } from "node:fs";
import { createHash } from "node:crypto";
import { basename, dirname, join, resolve } from "node:path";
import { prepare } from "../benchmarks/prepare";
const arg = (name: string) => { const index = process.argv.indexOf(`--${name}`); return index < 0 ? null : process.argv[index + 1] ?? null; };
const resources = arg("resources"), target = arg("target"), out = arg("out");
const serverQualification = process.argv.includes("--server-qualification");
if (!resources || !target || !out) throw new Error("package-native.ts --resources EXTRACTED_PACKAGE_SERVERS --target PRIVATE_CARGO_TARGET --out PROVENANCE.json");
if (process.platform !== "darwin" && process.platform !== "linux") throw new Error("Qualification packages support macOS and Linux only");
const root = resolve(import.meta.dir, "../.."), servers = resolve(resources), targetDir = resolve(target);
const entries = await readdir(servers);
const server = entries.filter(name => name.startsWith("noli-server-"));
if (server.length !== 1) throw new Error("Expected exactly one pinned packaged server");
const arch = process.arch === "arm64" ? "aarch64" : process.arch === "x64" ? "x86_64" : null;
if (!arch) throw new Error(`Unsupported qualification architecture: ${process.arch}`);
const expected = `noli-server-${process.platform === "darwin" ? "macos" : "linux"}-${arch}`;
if (server[0] !== expected) throw new Error(`Expected host resource ${expected}`);
const hashes: Record<string, string> = {};
async function hashTree(directory: string, prefix = "", destination = hashes): Promise<void> {
  for (const entry of await readdir(directory, { withFileTypes: true })) {
    const path = join(directory, entry.name), name = prefix + entry.name;
    if (entry.isDirectory()) await hashTree(path, `${name}/`, destination);
    else if (entry.isFile()) { const hash = createHash("sha256"); for await (const chunk of createReadStream(path)) hash.update(chunk); destination[name] = hash.digest("hex"); }
    else throw new Error(`Non-regular packaged resource: ${name}`);
  }
}
await hashTree(servers);
const sourceSha256: Record<string, string> = {};
await hashTree(join(root, "src"), "src/", sourceSha256);
await hashTree(join(root, "src-tauri/src"), "src-tauri/src/", sourceSha256);
await mkdir(join(root, "src-tauri/resources"), { recursive: true });
await cp(servers, join(root, "src-tauri/resources/servers"), { recursive: true });
let qualifiedServer: Record<string, unknown> | null = null;
if (serverQualification) {
  await hashTree(resolve(root, "../crates/noli-server"), "crates/noli-server/", sourceSha256);
  const benchmarkDir = join(targetDir, "qualification-benchmark");
  const benchmark = await prepare(benchmarkDir, {});
  const command = ["cargo", "build", "--release", "--locked", "--package", "noli-server", "--features", "qualification"];
  const worker = Bun.spawn(command, { cwd: resolve(root, ".."), env: { ...process.env, CARGO_TARGET_DIR: targetDir, NOLI_BENCHMARK_BUNDLE_PATH: join(benchmarkDir, "models.json"), NOLI_BENCHMARK_BUNDLE_SHA256: benchmark.sha256 }, stdout: "inherit", stderr: "inherit" });
  if (await worker.exited !== 0) throw new Error("Qualification-only server build failed");
  const binary = join(targetDir, "release/noli-server"), hash = createHash("sha256");
  for await (const chunk of createReadStream(binary)) hash.update(chunk);
  qualifiedServer = { command, sha256: hash.digest("hex"), originalSha256: hashes[expected], benchmark, semantics: "Locally built feature-gated recovery/activation probes; not the original CI server" };
  await copyFile(binary, join(root, "src-tauri/resources/servers", expected));
  await copyFile(join(benchmarkDir, "provenance.json"), join(root, "src-tauri/resources/servers/benchmark-provenance.json"));
}
const args = ["bun", "run", "tauri", "build", "--features", "qualification", "--bundles", process.platform === "darwin" ? "app,dmg" : "appimage", "--config", JSON.stringify({ identifier: "codes.noli.qualification", build: { beforeBuildCommand: "bun run build" } }), "--ci"];
const build = Bun.spawn(args, { cwd: root, env: { ...process.env, CARGO_TARGET_DIR: targetDir, VITE_NOLI_QUALIFICATION: "1", ...(process.platform === "linux" ? { APPIMAGE_EXTRACT_AND_RUN: "1" } : {}) }, stdout: "inherit", stderr: "inherit" });
const exitCode = await build.exited;
const provenance = { schemaVersion: 1, kind: "qualification-package-build", generatedAt: new Date().toISOString(), platform: process.platform, arch: process.arch, identifier: "codes.noli.qualification", resources: basename(servers), resourceSha256: hashes, qualifiedServer, sourceSha256, targetDir, command: args, exitCode };
await mkdir(dirname(resolve(out)), { recursive: true });
await writeFile(resolve(out), JSON.stringify(provenance, null, 2) + "\n");
if (exitCode !== 0) process.exitCode = exitCode;
