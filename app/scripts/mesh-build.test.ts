import { afterEach, expect, test } from "bun:test";
import { createHash } from "node:crypto";
import { appendFile, chmod, copyFile, cp, mkdir, mkdtemp, readFile, realpath, rm, symlink, writeFile } from "node:fs/promises";
import { tmpdir } from "node:os";
import { resolve } from "node:path";
import { gzipSync } from "node:zlib";
import { repoRoot } from "./server-build";

const temporaryRoots: string[] = [];
const originalFetch = globalThis.fetch;

afterEach(async () => {
  globalThis.fetch = originalFetch;
  for (const root of temporaryRoots.splice(0)) await rm(root, { recursive: true, force: true });
});

type Member = { filename: string; bytes: Buffer; type?: string };

function archive(members: Member[]): Buffer {
  const blocks: Buffer[] = [];
  for (const member of members) {
    const header = Buffer.alloc(512);
    header.write(member.filename, 0, 100, "ascii");
    header.write("0000755\0", 100, 8, "ascii");
    header.write(member.bytes.length.toString(8).padStart(11, "0") + "\0", 124, 12, "ascii");
    header.fill(32, 148, 156);
    header.write(member.type ?? "0", 156, 1, "ascii");
    Buffer.from([117, 115, 116, 97, 114, 0, 48, 48]).copy(header, 257);
    const checksum = header.reduce((sum, byte) => sum + byte, 0);
    header.write(checksum.toString(8).padStart(6, "0") + "\0 ", 148, 8, "ascii");
    blocks.push(header, member.bytes, Buffer.alloc((512 - member.bytes.length % 512) % 512));
  }
  blocks.push(Buffer.alloc(1024));
  return gzipSync(Buffer.concat(blocks));
}

async function fixture(changeMembers?: (members: Member[]) => Member[]) {
  const root = await realpath(await mkdtemp(resolve(tmpdir(), "noli-mesh-artifact-test-")));
  temporaryRoots.push(root);
  const scripts = resolve(root, "app/scripts");
  await mkdir(scripts, { recursive: true });
  for (const filename of ["mesh-build.ts", "server-build.ts"]) {
    await copyFile(resolve(repoRoot, "app/scripts", filename), resolve(scripts, filename));
  }
  await cp(resolve(repoRoot, "app/scripts/benchmarks"), resolve(scripts, "benchmarks"), { recursive: true });
  const lock = JSON.parse(await readFile(resolve(repoRoot, "mesh-core.lock.json"), "utf8"));
  const members: Member[] = [
    { filename: "noli-mesh", bytes: Buffer.from("verified executable\n") },
    { filename: "LICENSE", bytes: Buffer.from("Core release license\n") },
    { filename: "sbom.spdx.json", bytes: Buffer.from('{"spdxVersion":"SPDX-2.3"}\n') },
    { filename: "notices/GO-LICENSE", bytes: Buffer.from("Go release license\n") },
    { filename: "notices/MODULES.txt", bytes: Buffer.from("artifact-specific modules\n") },
    { filename: "notices/dependency@v1/LICENSE", bytes: Buffer.from("dependency release license\n") },
  ];
  // The Windows archive holds the same files with the helper named noli-mesh.exe.
  const windowsMembers = members.map((member, index) => index === 0 ? { ...member, filename: "noli-mesh.exe" } : member);
  const archives = new Map<string, Buffer>();
  for (const artifact of lock.artifacts) {
    const own = artifact.target === "windows-amd64" ? windowsMembers : members;
    const pins = own.map(member => ({
      filename: member.filename, size: member.bytes.length,
      sha256: createHash("sha256").update(member.bytes).digest("hex"),
    }));
    const bytes = archive(changeMembers ? changeMembers(own) : own);
    archives.set(artifact.archive.filename, bytes);
    artifact.executable = pins[0];
    artifact.license = pins[1];
    artifact.sbom = pins[2];
    artifact.notices = pins.slice(3);
    artifact.archive.size = bytes.length;
    artifact.archive.sha256 = createHash("sha256").update(bytes).digest("hex");
  }
  const bytes = archives.get("noli-mesh-darwin-arm64.tar.gz")!;
  await writeFile(resolve(root, "mesh-core.lock.json"), JSON.stringify(lock));
  let requests = 0;
  globalThis.fetch = (async (input: unknown, init?: RequestInit) => {
    requests++;
    expect([...new Headers(init?.headers)]).toEqual([]);
    expect(init?.credentials).toBe("omit");
    expect(init?.redirect).toBe("manual");
    const archiveBytes = archives.get(String(input).slice(`${lock.registry}/`.length));
    return archiveBytes ? new Response(new Uint8Array(archiveBytes)) : new Response(null, { status: 404 });
  }) as unknown as typeof fetch;
  // Each test loads a runtime-generated module path to isolate repoRoot/cache state.
  const module = await import(resolve(scripts, "mesh-build.ts"));
  return { root, module, lock, bytes, members, requests: () => requests };
}

test("the lock pins every desktop target with its helper name and minimum OS", async () => {
  const lock = JSON.parse(await readFile(resolve(repoRoot, "mesh-core.lock.json"), "utf8"));
  expect(lock.registry).toBe(`https://github.com/MelonSmasher/noli-mesh-core/releases/download/v${lock.version}`);
  const pinned = Object.fromEntries(lock.artifacts.map((artifact: { target: string; executable: { filename: string }; minimum?: string }) =>
    [artifact.target, [artifact.executable.filename, artifact.minimum ?? null]]));
  expect(pinned).toEqual({
    "darwin-arm64": ["noli-mesh", "13.0"],
    "darwin-amd64": ["noli-mesh", "12.0"],
    "linux-amd64": ["noli-mesh", null],
    "linux-arm64": ["noli-mesh", null],
    "windows-amd64": ["noli-mesh.exe", "10.0"],
  });
});

test("every supported target stages verified artifacts and reuses cache without network", async () => {
  const setup = await fixture();
  const targets = [
    ["macos", "aarch64", "darwin-arm64", ""], ["macos", "x86_64", "darwin-amd64", ""],
    ["linux", "x86_64", "linux-amd64", ""], ["windows", "x86_64", "windows-amd64", ".exe"],
    ["linux", "aarch64", "linux-arm64", ""],
  ];
  for (const [os, arch, target, suffix] of targets) {
    const mesh = await setup.module.buildMesh(os, arch);
    expect(mesh.filename).toBe(`noli-mesh-${os}-${arch}${suffix}`);
    expect(mesh.artifact.target).toBe(target);
    expect(mesh.executable).toBe(resolve(setup.root, "target/mesh/core", setup.lock.version, target, `noli-mesh${suffix}`));
    expect(await readFile(mesh.executable, "utf8")).toBe("verified executable\n");
    await setup.module.stageMeshNotices(resolve(setup.root, "staged"), mesh);
    for (const member of setup.members.slice(1)) {
      expect(new Uint8Array(await readFile(resolve(setup.root, "staged/resources/mesh-notices", member.filename)))).toEqual(new Uint8Array(member.bytes));
    }
  }
  expect(setup.requests()).toBe(5);
  globalThis.fetch = (async () => { throw new Error("offline"); }) as unknown as typeof fetch;
  for (const [os, arch] of targets) await setup.module.buildMesh(os, arch);
  expect(setup.requests()).toBe(5);
});

test("a pin naming the wrong helper for its platform is refused before any download", async () => {
  const setup = await fixture();
  for (const [target, os, arch, wrong] of [["windows-amd64", "windows", "x86_64", "noli-mesh"], ["linux-amd64", "linux", "x86_64", "noli-mesh.exe"], ["linux-arm64", "linux", "aarch64", "noli-mesh.exe"]]) {
    const lock = structuredClone(setup.lock);
    lock.artifacts.find((artifact: { target: string }) => artifact.target === target).executable.filename = wrong;
    await writeFile(resolve(setup.root, "mesh-core.lock.json"), JSON.stringify(lock));
    await expect(setup.module.buildMesh(os, arch)).rejects.toThrow("Invalid Mesh Core artifact inventory");
  }
  expect(setup.requests()).toBe(0);
});

test("a Windows archive whose helper lacks the .exe name is rejected before publishing a cache", async () => {
  const setup = await fixture(members => members.map(member => member.filename === "noli-mesh.exe" ? { ...member, filename: "noli-mesh" } : member));
  await expect(setup.module.buildMesh("windows", "x86_64")).rejects.toThrow("Unexpected Mesh Core archive member: noli-mesh");
  expect(await Bun.file(resolve(setup.root, `target/mesh/core/${setup.lock.version}/windows-amd64`)).exists()).toBe(false);
});

test("unsupported targets and incompatible contracts never access registry", async () => {
  const setup = await fixture();
  for (const [os, arch] of [["linux", "riscv64"], ["windows", "aarch64"], ["ios", "aarch64"]]) {
    await expect(setup.module.buildMesh(os, arch)).rejects.toThrow("Unsupported Mesh Core");
  }
  setup.lock.contracts.state = 2;
  await writeFile(resolve(setup.root, "mesh-core.lock.json"), JSON.stringify(setup.lock));
  await expect(setup.module.buildMesh("macos", "aarch64")).rejects.toThrow("incompatible");
  expect(setup.requests()).toBe(0);
});

for (const [name, change] of [
  ["traversal", (members: Member[]) => [...members, { filename: "../escaped", bytes: Buffer.from("unsafe") }]],
  ["absolute path", (members: Member[]) => [...members, { filename: "/escaped", bytes: Buffer.from("unsafe") }]],
  ["symlink", (members: Member[]) => members.map((member, index) => index === 0 ? { ...member, type: "2" } : member)],
  ["hardlink", (members: Member[]) => members.map((member, index) => index === 0 ? { ...member, type: "1" } : member)],
  ["unexpected file", (members: Member[]) => [...members, { filename: "extra", bytes: Buffer.from("unsafe") }]],
  ["duplicate member", (members: Member[]) => [...members, members[0]]],
  ["missing member", (members: Member[]) => members.slice(1)],
  ["member hash", (members: Member[]) => members.map((member, index) => index === 0 ? { ...member, bytes: Buffer.alloc(member.bytes.length, 65) } : member)],
] as const) {
  test(`archive rejects ${name} before publishing a cache`, async () => {
    const setup = await fixture(change);
    await expect(setup.module.buildMesh("macos", "aarch64")).rejects.toThrow();
    expect(await Bun.file(resolve(setup.root, `target/mesh/core/${setup.lock.version}/darwin-arm64/noli-mesh`)).exists()).toBe(false);
  });
}

test("download archive hash and size must match the trusted pin", async () => {
  const setup = await fixture();
  for (const bytes of [Buffer.alloc(setup.bytes.length), setup.bytes.subarray(0, setup.bytes.length - 1)]) {
    globalThis.fetch = (async () => new Response(new Uint8Array(bytes))) as unknown as typeof fetch;
    await expect(setup.module.buildMesh("macos", "aarch64")).rejects.toThrow("integrity mismatch");
  }
});

for (const corruption of ["executable", "archive", "notice", "symlink", "extra", "mode"] as const) {
  test(`corrupt ${corruption} cache fails closed without download or repair`, async () => {
    const setup = await fixture();
    const mesh = await setup.module.buildMesh("macos", "aarch64");
    if (corruption === "executable") await appendFile(mesh.executable, "corrupt");
    else if (corruption === "archive") await appendFile(resolve(mesh.artifactDirectory, mesh.artifact.archive.filename), "corrupt");
    else if (corruption === "notice") await rm(resolve(mesh.artifactDirectory, "notices/GO-LICENSE"));
    else if (corruption === "extra") await writeFile(resolve(mesh.artifactDirectory, "unexpected"), "corrupt");
    else if (corruption === "mode") await chmod(mesh.executable, 0o644);
    else {
      await rm(mesh.executable);
      await symlink(resolve(mesh.artifactDirectory, "LICENSE"), mesh.executable);
    }
    await expect(setup.module.buildMesh("macos", "aarch64")).rejects.toThrow();
    await expect(setup.module.stageMeshNotices(resolve(setup.root, "staged"), mesh)).rejects.toThrow();
    expect(setup.requests()).toBe(1);
  });
}

test("anonymous download never falls back after an HTTP failure", async () => {
  const setup = await fixture();
  let requests = 0;
  globalThis.fetch = (async (input: unknown, init?: RequestInit) => {
    requests++;
    expect(String(input)).toBe(`${setup.lock.registry}/noli-mesh-darwin-arm64.tar.gz`);
    expect([...new Headers(init?.headers)]).toEqual([]);
    expect(init?.credentials).toBe("omit");
    return new Response(null, { status: 403 });
  }) as typeof fetch;
  await expect(setup.module.buildMesh("macos", "aarch64")).rejects.toThrow("HTTP 403");
  expect(requests).toBe(1);
});

test("anonymous downloads follow HTTPS redirects to storage without credentials", async () => {
  const setup = await fixture();
  const urls: string[] = [];
  globalThis.fetch = (async (input: unknown, init?: RequestInit) => {
    urls.push(String(input));
    expect([...new Headers(init?.headers)]).toEqual([]);
    expect(init?.credentials).toBe("omit");
    expect(init?.redirect).toBe("manual");
    return urls.length === 1
      ? new Response(null, { status: 302, headers: { location: "https://release-assets.githubusercontent.com/mesh" } })
      : new Response(new Uint8Array(setup.bytes));
  }) as typeof fetch;
  await setup.module.buildMesh("macos", "aarch64");
  expect(urls).toEqual([`${setup.lock.registry}/noli-mesh-darwin-arm64.tar.gz`, "https://release-assets.githubusercontent.com/mesh"]);
});

for (const location of ["http://storage.example/mesh", "file:///mesh", "https://user:password@storage.example/mesh"]) {
  test(`download refuses a non-anonymous HTTPS redirect: ${location}`, async () => {
    const setup = await fixture();
    let requests = 0;
    globalThis.fetch = (async () => {
      requests++;
      return new Response(null, { status: 302, headers: { location } });
    }) as typeof fetch;
    await expect(setup.module.buildMesh("macos", "aarch64")).rejects.toThrow("anonymous HTTPS URL");
    expect(requests).toBe(1);
  });
}

test("download refuses more than five redirects", async () => {
  const setup = await fixture();
  let requests = 0;
  globalThis.fetch = (async () => {
    requests++;
    return new Response(null, { status: 302, headers: { location: "/loop" } });
  }) as typeof fetch;
  await expect(setup.module.buildMesh("macos", "aarch64")).rejects.toThrow("redirect limit");
  expect(requests).toBe(6);
});

test("download refuses a body exceeding the pinned size", async () => {
  const setup = await fixture();
  globalThis.fetch = (async () => new Response(new Uint8Array(setup.bytes.length + 1))) as typeof fetch;
  await expect(setup.module.buildMesh("macos", "aarch64")).rejects.toThrow("exceeded pinned size");
});

test("download refuses a redirect without a location", async () => {
  const setup = await fixture();
  globalThis.fetch = (async () => new Response(null, { status: 302 })) as typeof fetch;
  await expect(setup.module.buildMesh("macos", "aarch64")).rejects.toThrow("redirect has no location");
});

test("download refuses a content length different from the pinned size", async () => {
  const setup = await fixture();
  globalThis.fetch = (async () => new Response(new Uint8Array(setup.bytes), {
    headers: { "content-length": String(setup.bytes.length + 1) },
  })) as typeof fetch;
  await expect(setup.module.buildMesh("macos", "aarch64")).rejects.toThrow("archive size mismatch");
});
