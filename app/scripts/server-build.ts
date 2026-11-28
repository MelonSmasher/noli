import { dirname, resolve } from "node:path";
import { fileURLToPath } from "node:url";
import { lstat, readFile, readdir } from "node:fs/promises";
import { createHash } from "node:crypto";
import { prepare, verifyBytes, type Provenance } from "./benchmarks/prepare";

export const repoRoot = resolve(dirname(fileURLToPath(import.meta.url)), "../..");

export async function run(command: string[], cwd = repoRoot): Promise<string> {
  const child = Bun.spawn(command, { cwd, env: process.env, stdout: "pipe", stderr: "inherit" });
  const output = await new Response(child.stdout).text();
  const status = await child.exited;
  if (status !== 0) throw new Error(`${command.join(" ")} exited ${status}`);
  return output;
}

let releaseBenchmarks: Promise<{ path: string; provenance: Provenance; manifest: string }> | undefined;
export async function benchmarkArtifact() {
  releaseBenchmarks ??= (async () => {
    const directory = resolve(repoRoot, "dist/benchmarks");
    const supplied = process.env.NOLI_BENCHMARK_BUNDLE_PATH;
    const provenance = await prepare(directory, supplied ? {
      input: supplied, sha256: process.env.NOLI_BENCHMARK_BUNDLE_SHA256,
    } : {});
    const path = resolve(directory, `${provenance.sha256}.models.json`);
    const bytes = await readFile(path);
    verifyBytes(bytes);
    if (createHash("sha256").update(bytes).digest("hex") !== provenance.sha256) throw new Error("Prepared benchmark artifact changed");
    process.env.NOLI_BENCHMARK_BUNDLE_PATH = path;
    process.env.NOLI_BENCHMARK_BUNDLE_SHA256 = provenance.sha256;
    return { path, provenance, manifest: resolve(directory, "provenance.json") };
  })();
  return releaseBenchmarks;
}

export async function buildServer(profile: "debug" | "release") {
  const benchmarks = profile === "release" ? await benchmarkArtifact() : null;
  const os = process.platform === "darwin" ? "macos" : process.platform === "linux" ? "linux"
    : process.platform === "win32" ? "windows" : null;
  const arch = process.arch === "arm64" ? "aarch64" : process.arch === "x64" ? "x86_64" : null;
  if (!os || !arch) throw new Error(`Unsupported server package host: ${process.platform}/${process.arch}`);
  const rustc = await run(["rustc", "-vV"]);
  const target = rustc.match(/^host: (.+)$/m)?.[1]?.trim();
  const system = { macos: "apple-darwin", linux: "linux", windows: "pc-windows-msvc" }[os];
  if (!target || !target.startsWith(`${arch}-`) || !target.includes(system)) {
    throw new Error(`Rust toolchain host does not match ${os}/${arch}: ${target ?? "unknown"}`);
  }
  const requestedTarget = process.env.TAURI_ENV_TARGET_TRIPLE;
  if (requestedTarget && requestedTarget !== target) {
    throw new Error(`Native server packaging supports host ${target}, not Tauri target ${requestedTarget}`);
  }
  const metadata = JSON.parse(await run(["cargo", "metadata", "--locked", "--no-deps", "--format-version", "1"]));
  const version: string = metadata.packages.find((pkg: { name: string }) => pkg.name === "noli-server").version;
  const serverPackageId: string = metadata.packages.find((pkg: { name: string }) => pkg.name === "noli-server").id;
  const gatewayPackageId: string = metadata.packages.find((pkg: { name: string }) => pkg.name === "noli-gateway").id;
  const args = ["cargo", "build", "--locked", "-p", "noli-server", "--bin", "noli-server", "--target", target, "--message-format=json-render-diagnostics"];
  if (profile === "release") args.push("--release");
  const output = await run(args);
  let executable: string | undefined;
  const gatewayBuilds = new Map<string, string>();
  for (const line of output.split("\n")) {
    if (!line.trim()) continue;
    const message = JSON.parse(line);
    if (message.reason === "build-script-executed" && message.package_id === gatewayPackageId) {
      const proof = message.env?.find((entry: string[]) => entry[0] === "NOLI_TRANSPORT_BUILD_PROVENANCE")?.[1];
      if (typeof message.out_dir !== "string" || proof !== resolve(message.out_dir, "anthropic-transport-build.json")) throw new Error("Selected gateway build omitted its exact native transport provenance");
      gatewayBuilds.set(message.out_dir, proof);
    }
    if (message.reason === "compiler-artifact" && message.package_id === serverPackageId && message.target.name === "noli-server" && message.executable) {
      executable = message.executable;
    }
  }
  if (!executable) throw new Error("Cargo did not produce the noli-server executable");
  if (gatewayBuilds.size !== 1) throw new Error("Cargo must report exactly one selected noli-gateway build-script output for this server build");
  const [outDir, provenancePath] = [...gatewayBuilds][0]!;
  const provenanceBytes = await readFile(provenancePath);
  const provenance = JSON.parse(provenanceBytes.toString("utf8"));
  if (provenance.schema !== 1 || provenance.target !== target || provenance.profile !== (profile === "debug" ? "debug" : "release")) throw new Error("Native transport provenance does not match the selected target/profile");
  for (const name of ["ssl", "crypto", "zlib"]) {
    const archive = provenance.native_archives?.[name];
    // The selected gateway build script hashed the actual linked archive. Its
    // distributable record contains a basename, never a packaging-time path.
    if (typeof archive?.file !== "string" || !/^[A-Za-z0-9][A-Za-z0-9._-]*$/.test(archive.file) || !/^[a-f0-9]{64}$/.test(archive.sha256)) throw new Error(`Native transport provenance omitted ${name}`);
  }
  const transportBuild = { path: provenancePath, sha256: createHash("sha256").update(provenanceBytes).digest("hex"),
    gateway_package_id: gatewayPackageId, server_package_id: serverPackageId, out_dir: outDir, target, profile,
    native_archive_evidence: "gateway-build-script-sha256",
    executable_sha256: createHash("sha256").update(await readFile(executable)).digest("hex") };
  const reported = (await run([executable, "--version"])).trim();
  if (reported !== `noli-server ${version}`) throw new Error(`Server version mismatch: ${reported}, expected ${version}`);
  return { executable, version, os, arch, filename: `noli-server-${os}-${arch}${os === "windows" ? ".exe" : ""}`, benchmarks, transportBuild };
}

export async function verifyAnthropicTransportNotices(directory: string) {
  const root = await lstat(directory);
  const manifestFile = await lstat(resolve(directory, "manifest.json"));
  if (!root.isDirectory() || root.isSymbolicLink() || !manifestFile.isFile() || manifestFile.isSymbolicLink()) throw new Error("Transport notices and manifest must be regular package-owned paths");
  const manifest = JSON.parse(await readFile(resolve(directory, "manifest.json"), "utf8"));
  if (manifest.schema !== 1 || manifest.kind !== "noli-anthropic-transport-notices" || !Array.isArray(manifest.files) || manifest.files.length === 0) throw new Error("Invalid Anthropic transport notice manifest");
  const names = new Set<string>(["manifest.json"]);
  for (const file of manifest.files) {
    if (typeof file.path !== "string" || !/^[A-Za-z0-9][A-Za-z0-9._-]*$/.test(file.path) || names.has(file.path)
      || !Number.isSafeInteger(file.bytes) || file.bytes < 0 || !/^[a-f0-9]{64}$/.test(file.sha256)) throw new Error("Invalid/duplicate transport notice entry");
    names.add(file.path);
    const path = resolve(directory, file.path);
    const entry = await lstat(path);
    if (!entry.isFile() || entry.isSymbolicLink()) throw new Error(`Transport notice is not a regular file: ${file.path}`);
    const bytes = await readFile(path);
    if (bytes.length !== file.bytes || createHash("sha256").update(bytes).digest("hex") !== file.sha256) throw new Error(`Transport notice integrity mismatch: ${file.path}`);
  }
  const actual = await readdir(directory);
  if (actual.length !== names.size || actual.some(name => !names.has(name))) throw new Error("Transport notice directory and manifest disagree");
  return manifest as { schema: 1; kind: string; files: { path: string; sha256: string; bytes: number; role: string }[] };
}
