#!/usr/bin/env node
// oxlint-disable effecttsgo/node-builtin-import -- Release tooling: stages files and runs flatpak.
/**
 * Builds the Flatpak from the qualified AppImage (into /app/noli) and the headless archive (into
 * /app/lib/noli), unprivileged: the Platform runtime and Electron2.BaseApp (zypak) must already be
 * installed where `flatpak info` finds them.
 */
import * as NodeChildProcess from "node:child_process";
import * as NodeFSP from "node:fs/promises";
import * as NodePath from "node:path";
import * as NodeUtil from "node:util";

export const APP_ID = "codes.noli.Noli";
export const RUNTIME_BRANCH = "25.08";
const BASE_APP = `org.electronjs.Electron2.BaseApp//${RUNTIME_BRANCH}`;
const BRANCH = "stable";
const RUNTIME_REPO = "https://dl.flathub.org/repo/flathub.flatpakrepo";
const PACKAGING = NodePath.join(import.meta.dirname, "..", "packaging", "flatpak");
/** AppImage-only parts of the extracted image; the Flatpak brings its own sandbox and entry. */
const APPIMAGE_ONLY = ["AppRun", ".DirIcon", "usr", "noli.desktop", "noli.png", "chrome-sandbox"];
const USAGE = `Usage: node scripts/package-flatpak.ts --appimage <Noli_<v>_<cpu>.AppImage>
  --archive <noli-<v>-linux-<cpu>.tar.gz> --version <X.Y.Z> --date <YYYY-MM-DD> --output-dir <dir>
Builds for this machine's CPU, x86-64 or ARM; both inputs must match it.`;

/** Flatpak's words for Node's CPU names. */
export const FLATPAK_ARCH = { x64: "x86_64", arm64: "aarch64" } as const;
export type FlatpakArch = (typeof FLATPAK_ARCH)[keyof typeof FLATPAK_ARCH];

export const flatpakBundleName = (version: string, arch: FlatpakArch) =>
  `Noli_${version}_${arch}.flatpak`;

export const renderMetadata = (arch: FlatpakArch) =>
  [
    "[Application]",
    `name=${APP_ID}`,
    `runtime=org.freedesktop.Platform/${arch}/${RUNTIME_BRANCH}`,
    `sdk=org.freedesktop.Sdk/${arch}/${RUNTIME_BRANCH}`,
    "command=noli-desktop",
    "",
  ].join("\n");

export const renderMetainfo = (template: string, version: string, date: string) => {
  if (!/^\d+\.\d+\.\d+$/.test(version)) throw new Error(`Unexpected version: ${version}`);
  if (!/^\d{4}-\d{2}-\d{2}$/.test(date)) throw new Error(`Unexpected date: ${date}`);
  return template.replace("@VERSION@", version).replace("@DATE@", date);
};

const execFile = NodeUtil.promisify(NodeChildProcess.execFile);
const run = async (command: string, args: ReadonlyArray<string>, cwd?: string) =>
  (await execFile(command, args, { cwd, maxBuffer: 64 * 1024 * 1024 })).stdout;

async function packageFlatpak(input: {
  readonly appImage: string;
  readonly archive: string;
  readonly version: string;
  readonly date: string;
  readonly outputDir: string;
  readonly arch: FlatpakArch;
}) {
  const baseApp = NodePath.join(
    (await run("flatpak", ["info", "--show-location", BASE_APP])).trim(),
    "files",
  );
  await NodeFSP.mkdir(input.outputDir, { recursive: true });
  const temporary = await NodeFSP.mkdtemp(NodePath.join(input.outputDir, ".flatpak-"));
  try {
    const build = NodePath.join(temporary, "build");
    const files = NodePath.join(build, "files");
    const share = NodePath.join(files, "share");
    await NodeFSP.mkdir(NodePath.join(files, "lib", "noli"), { recursive: true });
    await NodeFSP.mkdir(NodePath.join(build, "var"));

    for (const part of ["bin", "lib", "share"]) {
      await NodeFSP.cp(NodePath.join(baseApp, part), NodePath.join(files, part), {
        recursive: true,
        verbatimSymlinks: true,
        filter: (source) => !source.startsWith(NodePath.join(baseApp, "lib", "debug")),
      });
    }

    await run(NodePath.resolve(input.appImage), ["--appimage-extract"], temporary);
    const extracted = NodePath.join(temporary, "squashfs-root");
    const icons = NodePath.join(extracted, "usr", "share", "icons", "hicolor");
    for (const size of await NodeFSP.readdir(icons)) {
      const icon = NodePath.join(icons, size, "apps", "noli.png");
      const target = NodePath.join(share, "icons", "hicolor", size, "apps", `${APP_ID}.png`);
      await NodeFSP.mkdir(NodePath.dirname(target), { recursive: true });
      await NodeFSP.copyFile(icon, target);
    }
    for (const name of APPIMAGE_ONLY) {
      await NodeFSP.rm(NodePath.join(extracted, name), { recursive: true, force: true });
    }
    await NodeFSP.rename(extracted, NodePath.join(files, "noli"));

    const headless = NodePath.join(files, "lib", "noli");
    await run("tar", [
      "-xzf",
      NodePath.resolve(input.archive),
      "--strip-components=1",
      "-C",
      headless,
    ]);
    // install.sh lays out ~/.local; the Flatpak updates only by installing a newer bundle.
    await NodeFSP.rm(NodePath.join(headless, "install.sh"));
    const reported = (await run(NodePath.join(headless, "noli"), ["--version"])).trim();
    if (reported !== `noli v${input.version}`) {
      throw new Error(`The headless archive reports ${reported}, not noli v${input.version}`);
    }

    const launcher = NodePath.join(files, "bin", "noli-desktop");
    await NodeFSP.copyFile(NodePath.join(PACKAGING, "noli-desktop"), launcher);
    await NodeFSP.chmod(launcher, 0o755);
    await NodeFSP.mkdir(NodePath.join(share, "applications"), { recursive: true });
    await NodeFSP.copyFile(
      NodePath.join(PACKAGING, `${APP_ID}.desktop`),
      NodePath.join(share, "applications", `${APP_ID}.desktop`),
    );
    await NodeFSP.mkdir(NodePath.join(share, "metainfo"), { recursive: true });
    const template = await NodeFSP.readFile(
      NodePath.join(PACKAGING, `${APP_ID}.metainfo.xml`),
      "utf8",
    );
    await NodeFSP.writeFile(
      NodePath.join(share, "metainfo", `${APP_ID}.metainfo.xml`),
      renderMetainfo(template, input.version, input.date),
    );
    await NodeFSP.mkdir(NodePath.join(share, "licenses", APP_ID), { recursive: true });
    await NodeFSP.copyFile(
      NodePath.join(import.meta.dirname, "..", "LICENSE"),
      NodePath.join(share, "licenses", APP_ID, "LICENSE"),
    );

    await NodeFSP.writeFile(NodePath.join(build, "metadata"), renderMetadata(input.arch));
    const permissions = JSON.parse(
      await NodeFSP.readFile(NodePath.join(PACKAGING, "permissions.json"), "utf8"),
    ) as ReadonlyArray<string>;
    await run("flatpak", ["build-finish", "--command=noli-desktop", ...permissions, build]);
    const repository = NodePath.join(temporary, "repo");
    // --disable-sandbox: exporting runs no build commands, and CI containers forbid bubblewrap.
    await run("flatpak", [
      "build-export",
      "--disable-sandbox",
      `--arch=${input.arch}`,
      repository,
      build,
      BRANCH,
    ]);
    const bundle = NodePath.join(input.outputDir, flatpakBundleName(input.version, input.arch));
    await run("flatpak", [
      "build-bundle",
      `--arch=${input.arch}`,
      `--runtime-repo=${RUNTIME_REPO}`,
      repository,
      bundle,
      APP_ID,
      BRANCH,
    ]);
    return bundle;
  } finally {
    await NodeFSP.rm(temporary, { recursive: true, force: true });
  }
}

if (import.meta.main) {
  const { values } = NodeUtil.parseArgs({
    options: {
      appimage: { type: "string" },
      archive: { type: "string" },
      version: { type: "string" },
      date: { type: "string" },
      "output-dir": { type: "string" },
    },
  });
  const { appimage, archive, version, date } = values;
  const outputDir = values["output-dir"];
  // oxlint-disable-next-line noli/no-global-process-runtime -- Standalone Node tooling has no Effect runtime.
  const host = process.arch;
  const arch = host === "x64" || host === "arm64" ? FLATPAK_ARCH[host] : null;
  if (!appimage || !archive || !version || !date || !outputDir || !arch) {
    process.stderr.write(`${USAGE}\n`);
    process.exitCode = 1;
  } else {
    packageFlatpak({ appImage: appimage, archive, version, date, outputDir, arch }).then(
      (bundle) => process.stdout.write(`Wrote ${bundle}\n`),
      (error: unknown) => {
        process.stderr.write(
          `package-flatpak: ${error instanceof Error ? error.message : String(error)}\n`,
        );
        process.exitCode = 1;
      },
    );
  }
}
