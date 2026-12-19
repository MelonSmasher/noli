/// <reference types="node" />
// Stages the pinned Noli Mesh Core helper. Ported from Noli's app/scripts/mesh-build.ts:
// the lock file is the trust root, every byte is verified before it is written, and a
// corrupt cache is an error, never a reason to fetch something else or build from source.
// oxlint-disable effecttsgo/node-builtin-import, effecttsgo/global-console, effecttsgo/global-fetch -- A standalone build script with no Effect runtime: it verifies and writes files, downloads from the registry and prints the staged path.
import * as NodeCrypto from "node:crypto";
import * as NodeFSP from "node:fs/promises";
import * as NodePath from "node:path";
import * as NodeZlib from "node:zlib";

interface PinnedFile {
  readonly filename: string;
  readonly sha256: string;
  readonly size: number;
}
interface MeshContracts {
  readonly desktop_ipc: number;
  readonly mesh_wire: number;
  readonly state: number;
}
interface MeshArtifact {
  readonly target: string;
  readonly schema_version: number;
  readonly version: string;
  readonly source_commit: string;
  readonly contracts: MeshContracts;
  readonly archive: PinnedFile;
  readonly executable: PinnedFile;
  readonly license: PinnedFile;
  readonly sbom: PinnedFile;
  readonly notices: ReadonlyArray<PinnedFile>;
}
interface MeshLock {
  readonly registry: string;
  readonly schema_version: number;
  readonly version: string;
  readonly source_commit: string;
  readonly contracts: MeshContracts;
  readonly artifacts: ReadonlyArray<MeshArtifact>;
}

const version = "0.2.0-rc.10";
const registry = `https://github.com/MelonSmasher/noli-mesh-core/releases/download/v${version}`;
const sourceCommit = "0c7f61b82f2592f84de01f64bb46c1822aeb9509";
const meshDirectory = import.meta.dirname;
const stagedDirectory = NodePath.join(meshDirectory, "staged");

const inventory = (artifact: MeshArtifact): ReadonlyArray<PinnedFile> => [
  artifact.executable,
  artifact.license,
  artifact.sbom,
  ...artifact.notices,
];

const safeMember = (filename: string) =>
  /^[\x21-\x7e]+$/.test(filename) &&
  !filename.includes("\\") &&
  !filename.includes(":") &&
  filename.split("/").every((part) => part !== "" && part !== "." && part !== "..");

function validateRelease(
  value: Pick<MeshLock, "schema_version" | "version" | "source_commit" | "contracts">,
) {
  if (
    value.schema_version !== 1 ||
    value.version !== version ||
    value.source_commit !== sourceCommit ||
    value.contracts?.desktop_ipc !== 4 ||
    value.contracts?.mesh_wire !== 1 ||
    value.contracts?.state !== 2
  ) {
    throw new Error("Mesh Core lock has an incompatible release or contract");
  }
}

async function pinnedArtifact(target: string): Promise<MeshArtifact> {
  const lock: MeshLock = JSON.parse(
    await NodeFSP.readFile(NodePath.join(meshDirectory, "mesh-core.lock.json"), "utf8"),
  );
  validateRelease(lock);
  if (lock.registry !== registry || !Array.isArray(lock.artifacts)) {
    throw new Error("Invalid Mesh Core registry pin");
  }
  const matches = lock.artifacts.filter((artifact) => artifact.target === target);
  const artifact = matches[0];
  if (matches.length !== 1 || artifact === undefined) {
    throw new Error(`No unique pinned Mesh Core artifact for ${target}`);
  }
  validateRelease(artifact);
  const executable = target.startsWith("windows-") ? "noli-mesh.exe" : "noli-mesh";
  if (
    artifact.archive.filename !== `noli-mesh-${target}.tar.gz` ||
    artifact.executable.filename !== executable ||
    artifact.license.filename !== "LICENSE" ||
    artifact.sbom.filename !== "sbom.spdx.json" ||
    !Array.isArray(artifact.notices) ||
    artifact.notices.length === 0 ||
    artifact.notices.some((file: PinnedFile) => !file.filename.startsWith("notices/"))
  ) {
    throw new Error("Invalid Mesh Core artifact inventory");
  }
  const files = [artifact.archive, ...inventory(artifact)];
  if (
    new Set(files.map((file) => file.filename)).size !== files.length ||
    files.some(
      (file) =>
        !safeMember(file.filename) ||
        !/^[a-f0-9]{64}$/.test(file.sha256) ||
        !Number.isSafeInteger(file.size) ||
        file.size <= 0,
    )
  ) {
    throw new Error("Invalid Mesh Core file pin");
  }
  return artifact;
}

function verifyBytes(bytes: Uint8Array, file: PinnedFile) {
  if (
    bytes.byteLength !== file.size ||
    NodeCrypto.createHash("sha256").update(bytes).digest("hex") !== file.sha256
  ) {
    throw new Error(`Mesh Core integrity mismatch: ${file.filename}`);
  }
}

async function exists(path: string): Promise<boolean> {
  try {
    await NodeFSP.lstat(path);
    return true;
  } catch (error) {
    if ((error as NodeJS.ErrnoException).code === "ENOENT") return false;
    throw error;
  }
}

async function regularFile(path: string): Promise<Buffer> {
  if (!(await NodeFSP.lstat(path)).isFile()) {
    throw new Error(`Mesh Core cache contains a non-regular file: ${path}`);
  }
  return NodeFSP.readFile(path);
}

async function verifyCache(directory: string, artifact: MeshArtifact) {
  if (!(await NodeFSP.lstat(directory)).isDirectory()) {
    throw new Error("Mesh Core cache is not a regular directory");
  }
  const expected = new Map(
    [artifact.archive, ...inventory(artifact)].map((file) => [file.filename, file]),
  );
  const directories = new Set<string>();
  for (const filename of expected.keys()) {
    const parts = filename.split("/");
    for (let i = 1; i < parts.length; i++) directories.add(parts.slice(0, i).join("/"));
  }
  const walk = async (prefix: string) => {
    for (const entry of await NodeFSP.readdir(NodePath.resolve(directory, prefix), {
      withFileTypes: true,
    })) {
      const filename = prefix ? `${prefix}/${entry.name}` : entry.name;
      const file = expected.get(filename);
      if (entry.isDirectory() && directories.delete(filename)) await walk(filename);
      else if (entry.isFile() && file !== undefined) {
        verifyBytes(await regularFile(NodePath.resolve(directory, filename)), file);
        expected.delete(filename);
      } else throw new Error(`Unexpected Mesh Core cache member: ${filename}`);
    }
  };
  await walk("");
  if (expected.size || directories.size) {
    throw new Error("Mesh Core cache inventory is incomplete");
  }
  if (
    // oxlint-disable-next-line noli/no-global-process-runtime -- Standalone build script has no Effect runtime.
    process.platform !== "win32" &&
    ((await NodeFSP.lstat(NodePath.resolve(directory, artifact.executable.filename))).mode &
      0o111) !==
      0o111
  ) {
    throw new Error("Mesh Core cached executable lost execute permissions");
  }
}

async function boundedBody(body: ReadableStream<Uint8Array>, size: number): Promise<Buffer> {
  const reader = body.getReader();
  const bytes = Buffer.alloc(size);
  let offset = 0;
  try {
    for (;;) {
      const { value, done } = await reader.read();
      if (done) break;
      if (offset + value.byteLength > size) {
        throw new Error("Mesh Core archive exceeds pinned size");
      }
      bytes.set(value, offset);
      offset += value.byteLength;
    }
    return bytes.subarray(0, offset);
  } catch {
    throw new Error("Mesh Core archive download failed or exceeded pinned size");
  } finally {
    await reader.cancel().catch(() => {});
  }
}

async function download(artifact: MeshArtifact): Promise<Buffer> {
  let url = new URL(`${registry}/${artifact.archive.filename}`);
  const signal = AbortSignal.timeout(120_000);
  for (let redirects = 0; ; redirects++) {
    if (url.protocol !== "https:" || url.username || url.password) {
      throw new Error("Mesh Core download requires an anonymous HTTPS URL");
    }
    let response: Response;
    try {
      response = await fetch(url.href, { credentials: "omit", redirect: "manual", signal });
    } catch {
      throw new Error("Mesh Core registry request failed");
    }
    if ([301, 302, 303, 307, 308].includes(response.status)) {
      await response.body?.cancel();
      if (redirects >= 5) throw new Error("Mesh Core download exceeded redirect limit");
      const location = response.headers.get("location");
      if (!location) throw new Error("Mesh Core download redirect has no location");
      url = new URL(location, url);
      continue;
    }
    if (!response.ok) throw new Error(`Mesh Core registry returned HTTP ${response.status}`);
    const length = response.headers.get("content-length");
    if (length !== null && Number(length) !== artifact.archive.size) {
      throw new Error("Mesh Core archive size mismatch");
    }
    if (!response.body) throw new Error("Mesh Core registry returned an empty response");
    return boundedBody(response.body, artifact.archive.size);
  }
}

function tarText(header: Buffer, start: number, length: number): string {
  const field = header.subarray(start, start + length);
  const zero = field.indexOf(0);
  const bytes = zero < 0 ? field : field.subarray(0, zero);
  if (zero >= 0 && field.subarray(zero).some((byte) => byte !== 0)) {
    throw new Error("Invalid Mesh Core tar text field");
  }
  if (bytes.some((byte) => byte < 0x20 || byte > 0x7e)) {
    throw new Error("Invalid Mesh Core tar filename encoding");
  }
  return bytes.toString("ascii");
}

function tarOctal(header: Buffer, start: number, length: number): number {
  const field = header.subarray(start, start + length).toString("ascii");
  if (!/^[0-7]+[\0 ]*$/.test(field)) throw new Error("Invalid Mesh Core tar numeric field");
  const value = Number.parseInt(field, 8);
  if (!Number.isSafeInteger(value)) throw new Error("Oversized Mesh Core tar member");
  return value;
}

/** Parses and verifies the whole archive in memory; tar never touches the filesystem. */
function archiveFiles(archive: Buffer, artifact: MeshArtifact): Map<string, Buffer> {
  verifyBytes(archive, artifact.archive);
  const files = inventory(artifact);
  const maxOutputLength =
    files.reduce((size, file) => size + Math.ceil(file.size / 512) * 512 + 512, 0) + 1024 * 1024;
  const tar = NodeZlib.gunzipSync(archive, { maxOutputLength });
  if (tar.length % 512 !== 0) throw new Error("Invalid Mesh Core tar alignment");
  const expected = new Map(files.map((file) => [file.filename, file]));
  const result = new Map<string, Buffer>();
  let offset = 0;
  while (offset + 512 <= tar.length) {
    const header = tar.subarray(offset, offset + 512);
    if (header.every((byte) => byte === 0)) break;
    const checksum = tarOctal(header, 148, 8);
    const actual = header.reduce(
      (sum, byte, index) => sum + (index >= 148 && index < 156 ? 32 : byte),
      0,
    );
    if (
      actual !== checksum ||
      !header.subarray(257, 265).equals(Buffer.from([117, 115, 116, 97, 114, 0, 48, 48]))
    ) {
      throw new Error("Invalid Mesh Core tar header");
    }
    if (header[156] !== 48 && header[156] !== 0) {
      throw new Error("Mesh Core tar contains a non-regular member");
    }
    if (tarText(header, 157, 100)) throw new Error("Mesh Core tar contains a link target");
    const name = tarText(header, 0, 100);
    const prefix = tarText(header, 345, 155);
    const filename = prefix ? `${prefix}/${name}` : name;
    const file = expected.get(filename);
    if (!safeMember(filename) || !file || result.has(filename)) {
      throw new Error(`Unexpected Mesh Core archive member: ${filename}`);
    }
    const size = tarOctal(header, 124, 12);
    if (size !== file.size || offset + 512 + size > tar.length) {
      throw new Error(`Invalid Mesh Core member size: ${filename}`);
    }
    const bytes = tar.subarray(offset + 512, offset + 512 + size);
    verifyBytes(bytes, file);
    result.set(filename, bytes);
    offset += 512 + Math.ceil(size / 512) * 512;
  }
  if (
    result.size !== expected.size ||
    tar.length - offset < 1024 ||
    tar.subarray(offset).some((byte) => byte !== 0)
  ) {
    throw new Error("Mesh Core archive inventory or terminator is invalid");
  }
  return result;
}

function hostTarget(): string {
  const targets: Record<string, string> = {
    "darwin/arm64": "darwin-arm64",
    "darwin/x64": "darwin-amd64",
    "linux/x64": "linux-amd64",
    "linux/arm64": "linux-arm64",
    "win32/x64": "windows-amd64",
  };
  // oxlint-disable-next-line noli/no-global-process-runtime -- Standalone build script has no Effect runtime.
  const target = targets[`${process.platform}/${process.arch}`];
  if (!target) {
    // oxlint-disable-next-line noli/no-global-process-runtime -- Standalone build script has no Effect runtime.
    throw new Error(`Unsupported Mesh Core package target: ${process.platform}/${process.arch}`);
  }
  return target;
}

/** Returns the verified helper executable for `target`, downloading the pinned archive once. */
export async function stageMeshHelper(target = hostTarget()): Promise<string> {
  const artifact = await pinnedArtifact(target);
  const artifactDirectory = NodePath.join(stagedDirectory, version, target);
  if (await exists(artifactDirectory)) {
    await verifyCache(artifactDirectory, artifact);
  } else {
    const archive = await download(artifact);
    const files = archiveFiles(archive, artifact);
    const parent = NodePath.dirname(artifactDirectory);
    await NodeFSP.mkdir(parent, { recursive: true });
    const temporary = await NodeFSP.mkdtemp(NodePath.join(parent, `.${target}-`));
    try {
      await NodeFSP.writeFile(NodePath.join(temporary, artifact.archive.filename), archive, {
        flag: "wx",
        mode: 0o644,
      });
      for (const [filename, bytes] of files) {
        const destination = NodePath.join(temporary, filename);
        await NodeFSP.mkdir(NodePath.dirname(destination), { recursive: true });
        await NodeFSP.writeFile(destination, bytes, {
          flag: "wx",
          mode: filename === artifact.executable.filename ? 0o755 : 0o644,
        });
      }
      await verifyCache(temporary, artifact);
      try {
        await NodeFSP.rename(temporary, artifactDirectory);
      } catch (error) {
        if (!(await exists(artifactDirectory))) throw error;
        await verifyCache(artifactDirectory, artifact);
      }
    } finally {
      await NodeFSP.rm(temporary, { recursive: true, force: true });
    }
  }
  return NodePath.join(artifactDirectory, artifact.executable.filename);
}

if (import.meta.main) {
  const executable = await stageMeshHelper(process.argv[2]);
  // The server looks for this fixed name; the versioned directory keeps the verified inventory.
  const link = NodePath.join(stagedDirectory, NodePath.basename(executable));
  await NodeFSP.rm(link, { force: true });
  await NodeFSP.symlink(NodePath.relative(stagedDirectory, executable), link);
  console.log(link);
}
