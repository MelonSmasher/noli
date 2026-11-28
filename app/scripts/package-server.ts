import { chmod, copyFile, cp, mkdir, mkdtemp, readFile, rm, writeFile } from "node:fs/promises";
import { resolve } from "node:path";
import { buildServer, repoRoot, run, verifyAnthropicTransportNotices } from "./server-build";
import { buildMesh, stageMeshNotices } from "./mesh-build";
import { createHash } from "node:crypto";

if (process.argv.length > 2) throw new Error("Usage: bun run server:package (native host only)");
const server = await buildServer("release");
const mesh = await buildMesh(server.os, server.arch);
const output = resolve(repoRoot, "dist/headless");
await mkdir(output, { recursive: true });
const name = `noli-server-${server.version}-${server.os}-${server.arch}`;
const temporary = await mkdtemp(resolve(output, ".package-"));
try {
  const directory = resolve(temporary, name);
  await mkdir(directory);
  // Windows runs only `.exe` files; the server finds `noli-mesh.exe` beside itself.
  const suffix = server.os === "windows" ? ".exe" : "";
  for (const [source, executable] of [[server.executable, "noli-server"], [mesh.executable, "noli-mesh"]]) {
    await copyFile(source, resolve(directory, executable + suffix));
    await chmod(resolve(directory, executable + suffix), 0o755);
  }
  await stageMeshNotices(directory, mesh);
  const noticeSource = resolve(repoRoot, "vendor/wreq/distribution");
  const noticeTarget = resolve(directory, "resources/anthropic-transport-notices");
  await verifyAnthropicTransportNotices(noticeSource);
  await cp(noticeSource, noticeTarget, { recursive: true, errorOnExist: true, force: false });
  await verifyAnthropicTransportNotices(noticeTarget);
  const nativeBuild = await readFile(server.transportBuild.path);
  if (createHash("sha256").update(nativeBuild).digest("hex") !== server.transportBuild.sha256) throw new Error("Selected transport build record changed while packaging");
  if (createHash("sha256").update(await readFile(resolve(directory, "noli-server" + suffix))).digest("hex") !== server.transportBuild.executable_sha256) throw new Error("Selected server executable changed while packaging");
  await copyFile(server.transportBuild.path, resolve(directory, "resources/anthropic-transport-build.json"));
  await writeFile(resolve(directory, "resources/anthropic-transport-build-selection.json"), JSON.stringify({
    schema: 1, kind: "noli-anthropic-transport-build-selection", ...server.transportBuild,
    executable: "noli-server" + suffix,
    notices_manifest_sha256: createHash("sha256").update(await readFile(resolve(noticeTarget, "manifest.json"))).digest("hex"),
  }, null, 2) + "\n");
  if (server.benchmarks) await copyFile(server.benchmarks.manifest, resolve(directory, "benchmark-provenance.json"));
  await copyFile(resolve(repoRoot, "LICENSE"), resolve(directory, "LICENSE"));
  // The CLI's pairing comparison emoji are the Matrix SAS table (Apache-2.0), shipped with its licence.
  await copyFile(resolve(repoRoot, "packages/presentation/src/pairing/LICENSE"), resolve(directory, "resources/matrix-sas-emoji-LICENSE"));
  if (server.os === "linux") {
    for (const [source, destination] of [
      ["install-headless-user.sh", "install-user.sh"],
      ["headless-user-service.sh", "setup-user-service.sh"],
    ]) {
      const target = resolve(directory, destination);
      await copyFile(resolve(repoRoot, "app/scripts", source), target);
      await chmod(target, 0o755);
    }
  }
  const installation = server.os === "linux" ? `Linux per-user installation (no sudo):
  ./install-user.sh
This installs under ~/.local/lib/noli-server, exposes ~/.local/bin/noli-server,
and enables and starts noli-server.service in your systemd user session.
Add ~/.local/bin to your shell PATH if needed. Run from a normal user login;
the installer and service setup refuse root. A systemd user session is required.
The server automatically installs and updates private latest-stable official OMP,
its exact-version SDK on embedded Bun, and the independently released omp-noli
bridge. No separate OMP/Node/Bun installation is needed. First preparation and
updates need GitHub and npm access; verified existing selections work offline.
System OMP and profiles are untouched; failures never use a system fallback.
Keep HOME set to your real account home and host development tools on PATH.
To upgrade, extract a new archive and run its ./install-user.sh again.
The installer preserves unrelated files and refuses unrelated existing bin paths.
  systemctl --user status noli-server.service
  journalctl --user -u noli-server.service
  systemctl --user disable --now noli-server.service
  ~/.local/lib/noli-server/setup-user-service.sh --user # enable/restart again
The service runs foreground serve, not background start. Use systemctl --user
to manage it rather than noli-server start/stop. State remains in ~/.noli/server.
No system service or automatic lingering is configured. For operation after
logout, ask your administrator about loginctl enable-linger for your user.

Debian package installations use the same per-user service setup, run as your
normal user after installing the package with sudo:
  /usr/lib/noli-server/setup-user-service.sh --system
Here --system selects /usr/bin/noli-server; the service is still user-owned.
Do not run both installed versions as services for the same user/state directory.
` : server.os === "windows" ? `Windows: keep this extracted folder intact and run the commands above as
noli-server.exe from a normal, non-elevated session; the server and its Mesh
helper refuse to run as administrator. This archive installs no service or
scheduled task. Windows 10 or Windows Server 2016 or later is required.
` : `macOS: keep this extracted directory intact and run the commands above.
This archive does not install a launch agent or a system service. The Linux
install-user.sh and setup-user-service.sh helpers are not included on macOS.
`;
  await writeFile(resolve(directory, "README.txt"), `Noli headless server ${server.version} (${server.os}/${server.arch})

This package is independent of the Noli desktop application.
Run from this extracted directory:
  ./noli-server --version
  ./noli-server serve       # foreground; SIGINT/SIGTERM stops it
  ./noli-server start       # background; survives client disconnects
  ./noli-server status      # JSON process/socket status
  ./noli-server stop        # explicitly stop this independent server
  ./noli-server mesh login  # enroll this app-owned node; browser URL prints
  ./noli-server mesh status # peers, outgoing servers, incoming controllers
  ./noli-server mesh pair <peer-id>
  ./noli-server mesh approve <request-id> # on target, after comparing the emoji
  ./noli-server mesh confirm <request-id> # on controller, after comparing the emoji
  ./noli-server mesh revoke <controller-id>
  ./noli-server mesh disconnect

${installation}
Install and enroll separately on each machine. Discovery does not grant access.
Pairing authorizes only controller -> server; reverse control needs its own pair.
No system Tailscale, SSH server, LAN listener, or OS VPN configuration is needed.
Tailnet device approval/access policy still applies. Keep noli-mesh beside this
executable; it is supervised by the server and retains state in data_dir/mesh.
Remote external-editor launch is unavailable: app-owned networking is not shared
with VS Code/Zed. Git's own SSH transport is unaffected.

By default server state and workspace data are in ~/.noli/server.
Override NOLI_SERVER_DIR and NOLI_DATA_DIR for isolated deployments.
The desktop application's bundled local server uses separate state.
On every platform, the running server automatically prepares latest-stable
official OMP with required SHA-256 release integrity, its exact SDK with npm
integrity verification on embedded Bun, and the independent stable omp-noli
release. Neither package bundles or forks that plugin. No system OMP fallback
or separate OMP/Node/Bun installation is used; keep your real account HOME.
Private runtime state is in data_dir/managed-omp, with immutable releases and
separate state generations. Activation waits for private work to finish;
journal recovery blocks launches until native bindings are consistent.
Provider sign-in targets a private profile; system auth is never copied
automatically. Existing profiles require explicit stopped-source migration,
configuration/code trust and journaled restart recovery.
Native Global settings require separate mutual settings-sync authorization;
pairing alone is not consent. Authored content requires explicit publishing
and acceptance on each target. Secrets, code and local paths stay local.
Full native control is not complete: plan approval and live MCP/LSP/DAP
controllers need upstream public APIs, and supplemental bridge controls need
an unreleased independent plugin release. Current v0.3.2 child features remain.
Secrets default to Keychain on macOS and file storage on Linux.
Use serve/start --secret-store file to opt into file storage on macOS.
Run ./noli-server --help or ./noli-server serve --help for options.

MIT license: see LICENSE. Verified Mesh Core release license, SBOM and notices:
resources/mesh-notices/LICENSE, resources/mesh-notices/sbom.spdx.json,
and resources/mesh-notices/notices/ from the pinned release. The pairing
comparison emoji are the Matrix specification's SAS emoji table (Apache-2.0):
resources/matrix-sas-emoji-LICENSE.
The separately selected Anthropic transport redistribution inventory is:
resources/anthropic-transport-notices/manifest.json and every file listed there,
including actual BoringSSL91a66a59/Fiat licenses and AUTHORS, source provenance,
and the unmodified historical bindings notice (not a replacement for the actual
native source licenses). The selected Cargo gateway build script's native archive
basenames/SHA-256 hashes and compiler/toolchain record are retained unchanged in
resources/anthropic-transport-build.json. The build script hashes the actual linked
archive bytes; packaging consumes that record, not CWD archive files, and does not
claim to independently rehash native archives or include those archives here.
resources/anthropic-transport-build-selection.json binds that record and notice
manifest to this exact packaged server's SHA-256 and the same Cargo invocation.
These notices cover the newly selected transport, not a full dependency SBOM.
This archive does not redistribute the proprietary Claude CLI or its SDK.
`);
  const archive = resolve(output, `${name}.tar.gz`);
  await run(["tar", "-czf", archive, "-C", temporary, name]);
  console.log(`Headless package: ${archive}`);
} finally {
  await rm(temporary, { recursive: true, force: true });
}
