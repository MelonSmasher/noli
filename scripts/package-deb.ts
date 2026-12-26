#!/usr/bin/env node
// oxlint-disable effecttsgo/node-builtin-import -- Release tooling: stages files and runs dpkg.
/**
 * Builds `noli-server_<v>_<cpu>.deb`, the headless server only, from its archive. Without
 * install.sh, `noli update` sees a package install and leaves it to apt. No maintainer scripts:
 * each user runs `noli service install` themselves.
 */
import * as NodeChildProcess from "node:child_process";
import * as NodeFSP from "node:fs/promises";
import * as NodePath from "node:path";
import * as NodeUtil from "node:util";

const PACKAGE = "noli-server";
/** The ELF files the server always loads; optional native modules stay out of Depends. */
const linkedFiles = (cpu: keyof typeof DEB_ARCH) => [
  "noli",
  "noli-mesh",
  `resource-monitor/linux-${cpu}/noli-resource-monitor`,
  `node_modules/node-pty/prebuilds/linux-${cpu}/pty.node`,
];
const USAGE = `Usage: node scripts/package-deb.ts --archive <noli-<v>-linux-<cpu>.tar.gz> --version <X.Y.Z> --output-dir <dir>
Builds for this machine's CPU, x86-64 or ARM; the archive must match it.`;

/** Debian's words for Node's CPU names. */
export const DEB_ARCH = { x64: "amd64", arm64: "arm64" } as const;
export type DebArch = (typeof DEB_ARCH)[keyof typeof DEB_ARCH];

export const debName = (version: string, arch: DebArch) => `${PACKAGE}_${version}_${arch}.deb`;

export const renderControl = (input: {
  readonly version: string;
  readonly depends: string;
  readonly arch: DebArch;
}) => {
  if (!/^\d+\.\d+\.\d+$/.test(input.version))
    throw new Error(`Unexpected version: ${input.version}`);
  return [
    `Package: ${PACKAGE}`,
    `Version: ${input.version}`,
    `Architecture: ${input.arch}`,
    "Maintainer: Alex Markessinis <alex@markessinis.me>",
    "Section: devel",
    "Priority: optional",
    `Depends: ${input.depends}, git, ca-certificates`,
    "Homepage: https://github.com/MelonSmasher/noli",
    "Description: Noli server for machines without the desktop app",
    " The noli command serves Noli to browsers, the desktop app and paired machines.",
    " Nothing starts automatically: run `noli service install` as your user, and",
    " `noli service restart` after each upgrade.",
    "",
  ].join("\n");
};

export const README = `Noli server (noli-server package)

Run Noli as a background service for your user:

  noli service install

The service starts at login. To keep it running after you log out:

  sudo loginctl enable-linger "$USER"

This package does not update itself and \`noli update\` leaves it alone. To upgrade, download
the newer noli-server .deb from the releases page, then:

  sudo apt install ./noli-server_<version>_<cpu>.deb
  noli service restart

Releases: https://github.com/MelonSmasher/noli/releases
`;

const execFile = NodeUtil.promisify(NodeChildProcess.execFile);
const run = async (command: string, args: ReadonlyArray<string>, cwd?: string) =>
  (await execFile(command, args, { cwd, maxBuffer: 16 * 1024 * 1024 })).stdout;

/** Lays out the package tree under `root` and answers the folder the server lives in. */
export async function stageDebRoot(archive: string, root: string) {
  const lib = NodePath.join(root, "usr", "lib", "noli");
  await NodeFSP.mkdir(lib, { recursive: true });
  await run("tar", ["-xzf", NodePath.resolve(archive), "--strip-components=1", "-C", lib]);
  await NodeFSP.rm(NodePath.join(lib, "install.sh"));
  const bin = NodePath.join(root, "usr", "bin");
  await NodeFSP.mkdir(bin, { recursive: true });
  await NodeFSP.symlink("../lib/noli/noli", NodePath.join(bin, "noli"));
  const doc = NodePath.join(root, "usr", "share", "doc", PACKAGE);
  await NodeFSP.mkdir(doc, { recursive: true });
  await NodeFSP.copyFile(NodePath.join(lib, "LICENSE"), NodePath.join(doc, "copyright"));
  await NodeFSP.writeFile(NodePath.join(doc, "README"), README);
  return lib;
}

async function packageDeb(input: {
  readonly archive: string;
  readonly version: string;
  readonly outputDir: string;
  readonly cpu: keyof typeof DEB_ARCH;
}) {
  const arch = DEB_ARCH[input.cpu];
  await NodeFSP.mkdir(input.outputDir, { recursive: true });
  const temporary = await NodeFSP.mkdtemp(NodePath.join(input.outputDir, ".deb-"));
  try {
    const root = NodePath.join(temporary, "root");
    const lib = await stageDebRoot(input.archive, root);
    const reported = (await run(NodePath.join(lib, "noli"), ["--version"])).trim();
    if (reported !== `noli v${input.version}`) {
      throw new Error(`The archive reports ${reported}, not noli v${input.version}`);
    }
    // dpkg-shlibdeps needs a source package to read, and DEBIAN/ to treat the tree's own
    // libraries (lib/libatomic.so.1, found through $ORIGIN) as private.
    await NodeFSP.mkdir(NodePath.join(root, "DEBIAN"));
    await NodeFSP.mkdir(NodePath.join(temporary, "debian"));
    await NodeFSP.writeFile(
      NodePath.join(temporary, "debian", "control"),
      `Source: ${PACKAGE}\n\nPackage: ${PACKAGE}\nArchitecture: ${arch}\nDescription: Noli server\n`,
    );
    const shlibs = (
      await run(
        "dpkg-shlibdeps",
        ["-O", ...linkedFiles(input.cpu).map((file) => `-e${NodePath.join(lib, file)}`)],
        temporary,
      )
    ).trim();
    if (!shlibs.startsWith("shlibs:Depends=")) {
      throw new Error(`dpkg-shlibdeps reported no dependencies: ${shlibs}`);
    }
    await NodeFSP.writeFile(
      NodePath.join(root, "DEBIAN", "control"),
      renderControl({
        version: input.version,
        depends: shlibs.slice("shlibs:Depends=".length),
        arch,
      }),
    );
    // Unpacking applied this machine's umask; installed files must be writable by root alone.
    await run("chmod", ["-R", "u+rwX,go+rX,go-w", root]);
    const deb = NodePath.join(input.outputDir, debName(input.version, arch));
    await run("dpkg-deb", ["--root-owner-group", "-Zxz", "--build", root, deb]);
    return deb;
  } finally {
    await NodeFSP.rm(temporary, { recursive: true, force: true });
  }
}

if (import.meta.main) {
  const { values } = NodeUtil.parseArgs({
    options: {
      archive: { type: "string" },
      version: { type: "string" },
      "output-dir": { type: "string" },
    },
  });
  const { archive, version } = values;
  const outputDir = values["output-dir"];
  // oxlint-disable-next-line noli/no-global-process-runtime -- Standalone Node tooling has no Effect runtime.
  const host = process.arch;
  const cpu = host === "x64" || host === "arm64" ? host : null;
  if (!archive || !version || !outputDir || !cpu) {
    process.stderr.write(`${USAGE}\n`);
    process.exitCode = 1;
  } else {
    packageDeb({ archive, version, outputDir, cpu }).then(
      (deb) => process.stdout.write(`Wrote ${deb}\n`),
      (error: unknown) => {
        process.stderr.write(
          `package-deb: ${error instanceof Error ? error.message : String(error)}\n`,
        );
        process.exitCode = 1;
      },
    );
  }
}
