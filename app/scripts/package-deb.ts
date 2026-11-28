import { chmod, copyFile, mkdir, mkdtemp, rm, symlink, unlink, writeFile } from "node:fs/promises";
import { resolve } from "node:path";
import { repoRoot, run } from "./server-build";

if (process.platform !== "linux" || process.arch !== "x64") {
  throw new Error("Headless Debian packaging requires a native Linux x86-64 host");
}
if (process.argv.length > 2) throw new Error("Usage: bun run server:package:deb");
await run(["bun", "run", "server:package"], resolve(repoRoot, "app"));
const metadata = JSON.parse(await run(["cargo", "metadata", "--locked", "--no-deps", "--format-version", "1"]));
const version: string = metadata.packages.find((pkg: { name: string }) => pkg.name === "noli-server").version;
const output = resolve(repoRoot, "dist/headless");
const temporary = await mkdtemp(resolve(output, ".deb-"));
try {
  const root = resolve(temporary, "root");
  const lib = resolve(root, "usr/lib/noli-server");
  await mkdir(lib, { recursive: true });
  await run(["tar", "-xzf", resolve(output, `noli-server-${version}-linux-x86_64.tar.gz`), "--strip-components=1", "-C", lib]);
  // Debian owns the binaries; only per-user service setup applies after apt install.
  await unlink(resolve(lib, "install-user.sh"));
  const bin = resolve(root, "usr/bin");
  await mkdir(bin, { recursive: true });
  await symlink("../lib/noli-server/noli-server", resolve(bin, "noli-server"));
  const doc = resolve(root, "usr/share/doc/noli-server");
  await mkdir(doc, { recursive: true });
  await copyFile(resolve(repoRoot, "LICENSE"), resolve(doc, "copyright"));
  await copyFile(resolve(lib, "README.txt"), resolve(doc, "README"));
  // Resolve runtime library dependencies from the actual ELF executables.
  await mkdir(resolve(temporary, "debian"));
  await writeFile(resolve(temporary, "debian/control"), "Source: noli-server\n\nPackage: noli-server\nArchitecture: amd64\nDescription: Noli headless server\n");
  const dependencies = (await run(["dpkg-shlibdeps", "-O", `-e${lib}/noli-server`, `-e${lib}/noli-mesh`], temporary)).trim();
  if (!dependencies.startsWith("shlibs:Depends=")) throw new Error("dpkg-shlibdeps did not report runtime dependencies");
  const control = resolve(root, "DEBIAN");
  await mkdir(control);
  await writeFile(resolve(control, "control"), `Package: noli-server
Version: ${version}
Architecture: amd64
Maintainer: Alex Markessinis <alex@markessinis.me>
Section: devel
Priority: optional
Depends: ${dependencies.slice("shlibs:Depends=".length)}, git, ca-certificates
Homepage: https://github.com/MelonSmasher/noli
Description: Noli headless agent server and app-owned mesh helper
 Includes dependency notices. The OMP bridge is downloaded from stable releases.
 Install OMP separately. No service is enabled or started automatically.
`);
  await chmod(root, 0o755);
  const deb = resolve(output, `noli-server_${version}_amd64.deb`);
  await run(["dpkg-deb", "--root-owner-group", "--build", root, deb]);
  console.log(`Headless Debian package: ${deb}`);
} finally {
  await rm(temporary, { recursive: true, force: true });
}
