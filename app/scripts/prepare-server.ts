import { chmod, copyFile, mkdir, rm } from "node:fs/promises";
import { resolve } from "node:path";
import { buildServer, repoRoot, run } from "./server-build";
import { buildMesh, stageMeshNotices } from "./mesh-build";

const profile = process.argv[2] ?? "debug";
if (profile !== "debug" && profile !== "release") throw new Error("Usage: bun run server:prepare [debug|release]");
const server = await buildServer(profile);
const mesh = await buildMesh(server.os, server.arch);
const directory = resolve(repoRoot, "app/src-tauri/resources/servers");
// This generated staging tree is rebuilt from scratch so neither stale native
// binaries nor an omp-noli plugin staged by older versions can enter the bundle.
await rm(directory, { recursive: true, force: true });
await mkdir(directory, { recursive: true });
const destination = resolve(directory, server.filename);
await copyFile(server.executable, destination);
await chmod(destination, 0o755);
await copyFile(mesh.executable, resolve(directory, mesh.filename));
await chmod(resolve(directory, mesh.filename), 0o755);
await stageMeshNotices(directory, mesh);
// macOS keychain approvals are granted to a code identity. An ad-hoc signature
// is a fresh identity on every build, so each update re-prompted for every
// stored credential. Sign both helpers with the app's identity (Tauri reads the
// same APPLE_SIGNING_IDENTITY) and fixed identifiers before the app is sealed.
const identity = process.env.APPLE_SIGNING_IDENTITY;
if (process.platform === "darwin" && identity) {
  for (const [filename, identifier] of [[server.filename, "codes.noli.server"], [mesh.filename, "codes.noli.mesh"]]) {
    await run(["codesign", "--force", "--options", "runtime", "--timestamp", "--sign", identity,
      "--identifier", identifier, resolve(directory, filename)]);
  }
}
if (server.benchmarks) await copyFile(server.benchmarks.manifest, resolve(directory, "benchmark-provenance.json"));
console.log(`Staged desktop server: ${destination} (${profile}, ${server.version})`);
