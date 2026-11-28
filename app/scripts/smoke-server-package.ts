import { cp, mkdir, mkdtemp, readFile, readdir, rm, stat, writeFile } from "node:fs/promises";
import { tmpdir } from "node:os";
import { resolve } from "node:path";
import { repoRoot, verifyAnthropicTransportNotices } from "./server-build";
import { createHash } from "node:crypto";

// Exercise the distributable, not target/release or the artifact cache.
if (process.argv.length !== 2) throw new Error("Usage: bun run server:package:smoke");
const os = process.platform === "darwin" ? "macos" : process.platform;
const arch = process.arch === "arm64" ? "aarch64" : process.arch === "x64" ? "x86_64" : process.arch;
const archives = (await readdir(resolve(repoRoot, "dist/headless")))
  .filter(name => name.endsWith(`-${os}-${arch}.tar.gz`));
if (archives.length !== 1) throw new Error("Package smoke requires exactly one native headless archive");
const temporary = await mkdtemp(resolve(tmpdir(), "noli-package-smoke-"));
let server: Bun.Subprocess | undefined;
const env: Record<string, string> = {
  PATH: "/usr/bin:/bin", HOME: resolve(temporary, "home"), USERPROFILE: resolve(temporary, "home"),
  XDG_CONFIG_HOME: resolve(temporary, "config"), XDG_DATA_HOME: resolve(temporary, "xdg-data"),
  XDG_STATE_HOME: resolve(temporary, "state"), XDG_CACHE_HOME: resolve(temporary, "cache"),
  XDG_RUNTIME_DIR: resolve(temporary, "xdg-runtime"), TMPDIR: resolve(temporary, "tmp"),
  NOLI_SERVER_DIR: resolve(temporary, "runtime"), NOLI_DATA_DIR: resolve(temporary, "data"),
};
for (const directory of Object.values(env).filter(value => value.startsWith(temporary))) await mkdir(directory, { recursive: true, mode: 0o700 });
async function checked(command: string[], cwd = temporary) {
  const child = Bun.spawn(command, { cwd, env, stdout: "inherit", stderr: "inherit" });
  if (await child.exited !== 0) throw new Error(`${command[0]} failed`);
}
try {
  const extracted = resolve(temporary, "package");
  await mkdir(extracted);
  await checked(["/usr/bin/tar", "-xzf", resolve(repoRoot, "dist/headless", archives[0]!), "--strip-components=1", "-C", extracted]);
  const executable = resolve(extracted, "noli-server");
  for (const name of ["noli-server", "noli-mesh", "LICENSE", "resources/mesh-notices/LICENSE", "resources/mesh-notices/sbom.spdx.json", "resources/matrix-sas-emoji-LICENSE"]) {
    if (!(await stat(resolve(extracted, name))).isFile()) throw new Error(`Missing packaged file: ${name}`);
  }
  if (!(await stat(resolve(extracted, "resources/mesh-notices/notices"))).isDirectory()) throw new Error("Missing packaged Mesh Core notices");
  const notices = resolve(extracted, "resources/anthropic-transport-notices");
  const manifest = await verifyAnthropicTransportNotices(notices);
  const selection = JSON.parse(await readFile(resolve(extracted, "resources/anthropic-transport-build-selection.json"), "utf8"));
  const nativeBuildBytes = await readFile(resolve(extracted, "resources/anthropic-transport-build.json"));
  const nativeBuild = JSON.parse(nativeBuildBytes.toString("utf8"));
  const digest = (bytes: Uint8Array) => createHash("sha256").update(bytes).digest("hex");
  if (selection.schema !== 1 || selection.kind !== "noli-anthropic-transport-build-selection" || selection.profile !== "release" || selection.native_archive_evidence !== "gateway-build-script-sha256"
    || selection.executable !== "noli-server" || selection.sha256 !== digest(nativeBuildBytes)
    || selection.executable_sha256 !== digest(await readFile(executable))
    || selection.notices_manifest_sha256 !== digest(await readFile(resolve(notices, "manifest.json")))
    || nativeBuild.schema !== 1 || nativeBuild.target !== selection.target || nativeBuild.profile !== selection.profile
    || typeof nativeBuild.native_toolchain !== "string" || nativeBuild.native_toolchain.length === 0) throw new Error("Packaged selected-build provenance does not bind the actual server/native toolchain/notices");
  for (const name of ["ssl", "crypto", "zlib"]) {
    const archive = nativeBuild.native_archives?.[name];
    if (typeof archive?.file !== "string" || !/^[A-Za-z0-9][A-Za-z0-9._-]*$/.test(archive.file) || !/^[a-f0-9]{64}$/.test(archive.sha256)) throw new Error(`Packaged native provenance omitted ${name}`);
  }
  // Negative controls operate on disposable copies, never mutate the artifact.
  const license = manifest.files.find(file => file.path === "boringssl-91a66a59-LICENSE");
  if (!license) throw new Error("Actual selected BoringSSL license is absent from transport inventory");
  for (const fault of ["missing", "corrupt"] as const) {
    const copy = resolve(temporary, `notice-${fault}`);
    await cp(notices, copy, { recursive: true });
    const damaged = resolve(copy, license.path);
    if (fault === "missing") await rm(damaged); else await writeFile(damaged, "deliberately corrupted smoke negative control\n");
    let rejected = false;
    try { await verifyAnthropicTransportNotices(copy); } catch (error) {
      if (!(error instanceof Error) || !error.message.includes(license.path)) throw error;
      rejected = true;
    }
    if (!rejected) throw new Error(`Transport notice ${fault} negative control was accepted`);
  }
  await checked([executable, "--version"], extracted);
  const seed = process.env.NOLI_PACKAGE_SMOKE_SEED;
  if (seed !== undefined) {
    const testBinary = process.env.NOLI_PACKAGE_SMOKE_TEST_BINARY;
    if (!seed.startsWith("/") || !testBinary?.startsWith("/")) throw new Error("Managed mode requires explicit absolute NOLI_PACKAGE_SMOKE_SEED and prebuilt NOLI_PACKAGE_SMOKE_TEST_BINARY");
    if (!(await stat(seed)).isFile() || !(await stat(testBinary)).isFile()) throw new Error("Managed mode seed/test binary missing; lifecycle-only fallback is forbidden");
    const child = Bun.spawn([testBinary, "--ignored", "--exact", "packaged_headless_socket", "--nocapture", "--test-threads=1"], {
      cwd: extracted, env: { ...env, NOLI_PACKAGED_SERVER: executable, NOLI_PACKAGE_SMOKE_SEED: seed }, stdout: "inherit", stderr: "inherit",
    });
    if (await child.exited !== 0) throw new Error("Packaged managed-runtime qualification failed");
  }
  let identity: string | undefined;
  for (let cycle = 0; cycle < 2; cycle++) {
    server = Bun.spawn([executable, "serve", "--secret-store", "file"], { cwd: extracted, env, stdin: "ignore", stdout: "ignore", stderr: "ignore" });
    const deadline = Date.now() + 60_000;
    let ready = false;
    while (Date.now() < deadline) {
      if (server.exitCode !== null) throw new Error("Packaged server exited before readiness");
      const probe = Bun.spawn([executable, "mesh", "status"], { cwd: extracted, env, stdout: "pipe", stderr: "ignore" });
      const timer = setTimeout(() => probe.kill("SIGKILL"), 5_000);
      const text = await new Response(probe.stdout).text();
      const code = await probe.exited;
      clearTimeout(timer);
      if (code === 0) {
        const status = JSON.parse(text);
        if (status.enabled !== false || status.state !== "disabled" || typeof status.instance_id !== "string" || !/^[a-f0-9]{64}$/.test(status.instance_id)) {
          throw new Error("Fresh packaged helper must be disabled with a durable instance identity");
        }
        if (identity !== undefined && status.instance_id !== identity) throw new Error("Packaged helper identity changed on restart");
        identity = status.instance_id;
        ready = true;
        break;
      }
      await Bun.sleep(250);
    }
    if (!ready) throw new Error("Packaged server/helper did not become ready");
    const discovery = Bun.spawn([executable, "mesh", "discover"], { cwd: extracted, env, stdout: "pipe", stderr: "ignore" });
    const discoveryTimer = setTimeout(() => discovery.kill("SIGKILL"), 5_000);
    const discoveryText = await new Response(discovery.stdout).text();
    const discoveryCode = await discovery.exited;
    clearTimeout(discoveryTimer);
    if (discoveryCode === 0) {
      const result = JSON.parse(discoveryText);
      const peers = Array.isArray(result) ? result : result.peers;
      if (!Array.isArray(peers) || peers.length !== 0) throw new Error("Disabled helper discovery exposed peers");
    } else if (discoveryCode === null || discovery.signalCode !== null) {
      throw new Error("Offline discovery did not terminate normally");
    }
    const pairing = Bun.spawn([executable, "mesh", "pair", "a".repeat(64)], { cwd: extracted, env, stdout: "ignore", stderr: "ignore" });
    const pairingTimer = setTimeout(() => pairing.kill("SIGKILL"), 5_000);
    const pairingCode = await pairing.exited;
    clearTimeout(pairingTimer);
    if (pairingCode !== 1 || pairing.signalCode !== null) throw new Error("Disabled helper did not explicitly reject pairing");
    server.kill("SIGTERM");
    const timer = setTimeout(() => server?.kill("SIGKILL"), 40_000);
    const code = await server.exited;
    clearTimeout(timer);
    if (code !== 0) throw new Error("Packaged server did not shut down cleanly");
    const stopped = Bun.spawn([executable, "mesh", "status"], { cwd: extracted, env, stdout: "ignore", stderr: "ignore" });
    const stoppedTimer = setTimeout(() => stopped.kill("SIGKILL"), 5_000);
    const stoppedCode = await stopped.exited;
    clearTimeout(stoppedTimer);
    if (stoppedCode === 0 || stopped.signalCode !== null) throw new Error("Packaged helper socket remained reachable after shutdown");
  }
  console.log(seed === undefined
    ? "Headless archive lifecycle-only smoke passed (disabled discovery, durable Mesh identity, restart and shutdown); no managed-runtime or native parity qualification"
    : "Headless archive seeded managed-native socket scenario and independent fresh Mesh lifecycle smoke passed; not Anthropic parity");
} finally {
  if (server && server.exitCode === null) { server.kill("SIGKILL"); await server.exited; }
  await rm(temporary, { recursive: true, force: true });
}
