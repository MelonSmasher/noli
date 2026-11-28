import { chmod, copyFile, cp, mkdir, mkdtemp, readFile, rm, stat, writeFile } from "node:fs/promises";
import { resolve } from "node:path";
import { repoRoot, run } from "./server-build";
import { buildMesh, stageMeshNotices } from "./mesh-build";

// Consume the native Tauri build, not an AppImage launcher or a headless-only
// package. No flatpak-builder/bubblewrap invocation: assembly works in ordinary
// unprivileged CI containers. Runtime installation is the consumer's job.
if (process.platform !== "linux" || process.arch !== "x64" || process.argv.length !== 3) {
  throw new Error("Usage: bun scripts/package-flatpak.ts <native noli-app executable> (Linux x86_64 only)");
}
const executable = resolve(process.argv[2]!);
if (!(await stat(executable)).isFile()) throw new Error("Native GUI executable is missing");
const config = JSON.parse(await readFile(resolve(repoRoot, "app/src-tauri/tauri.conf.json"), "utf8"));
const version: string = config.version;
if (!/^\d+\.\d+\.\d+(?:-[\w.-]+)?$/.test(version)) throw new Error("Unsupported application version");
const resources = resolve(repoRoot, "app/src-tauri/resources/servers");
const mesh = await buildMesh("linux", "x86_64");
for (const name of ["noli-server-linux-x86_64"]) {
  if (!(await stat(resolve(resources, name))).isFile()) throw new Error(`Missing staged native resource: ${name}`);
}
const output = resolve(repoRoot, "dist/flatpak");
await mkdir(output, { recursive: true });
const temporary = await mkdtemp(resolve(output, ".package-"));
try {
  const build = resolve(temporary, "build");
  const files = resolve(build, "files");
  for (const path of ["bin", "lib/noli", "share/applications", "share/metainfo", "share/icons/hicolor/128x128/apps", "share/licenses/codes.noli.Noli"]) {
    await mkdir(resolve(files, path), { recursive: true });
  }
  await mkdir(resolve(build, "var"));
  await writeFile(resolve(build, "metadata"), `[Application]\nname=codes.noli.Noli\nruntime=org.gnome.Platform/x86_64/50\nsdk=org.gnome.Sdk/x86_64/50\n`);
  await copyFile(executable, resolve(files, "bin/noli-app"));
  await chmod(resolve(files, "bin/noli-app"), 0o755);
  await cp(resources, resolve(files, "lib/noli/servers"), { recursive: true });
  // Re-stage from the verified pinned release, not potentially stale resources.
  await copyFile(mesh.executable, resolve(files, "lib/noli/servers", mesh.filename));
  await stageMeshNotices(resolve(files, "lib/noli/servers"), mesh);
  await chmod(resolve(files, "lib/noli/servers/noli-server-linux-x86_64"), 0o755);
  await chmod(resolve(files, "lib/noli/servers/noli-mesh-linux-x86_64"), 0o755);
  await copyFile(resolve(repoRoot, "LICENSE"), resolve(files, "share/licenses/codes.noli.Noli/LICENSE"));
  await copyFile(resolve(repoRoot, "app/src-tauri/icons/128x128.png"), resolve(files, "share/icons/hicolor/128x128/apps/codes.noli.Noli.png"));
  await copyFile(resolve(repoRoot, "app/flatpak/codes.noli.Noli.desktop"), resolve(files, "share/applications/codes.noli.Noli.desktop"));
  const metainfo = (await readFile(resolve(repoRoot, "app/flatpak/codes.noli.Noli.metainfo.xml"), "utf8"))
    .replace("@VERSION@", version);
  await writeFile(resolve(files, "share/metainfo/codes.noli.Noli.metainfo.xml"), metainfo);
  await copyFile(resolve(repoRoot, "app/flatpak/noli"), resolve(files, "bin/noli"));
  await chmod(resolve(files, "bin/noli"), 0o755);
  const finish = JSON.parse(await readFile(resolve(repoRoot, "app/flatpak/permissions.json"), "utf8")) as string[];
  await run(["flatpak", "build-finish", "--command=noli", ...finish, build]);
  const repository = resolve(temporary, "repo");
  // Validate our repository-owned icon directly: Docker cannot create bwrap namespaces.
  await run(["flatpak", "build-export", "--disable-sandbox", "--arch=x86_64", repository, build, "devel"]);
  const bundle = resolve(output, `noli-${version}-linux-x86_64.flatpak`);
  await run(["flatpak", "build-bundle", "--arch=x86_64", "--runtime-repo=https://flathub.org/repo/flathub.flatpakrepo", repository, bundle, "codes.noli.Noli", "devel"]);
  console.log(`GUI Flatpak package: ${bundle}`);
} finally {
  await rm(temporary, { recursive: true, force: true });
}
