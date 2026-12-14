// oxlint-disable effecttsgo/node-builtin-import -- Install detection needs lstat, access(2) and realpath at the adapter boundary.
/**
 * How this build was installed, and so how it can update: itself, through a release link, or not
 * at all because something else manages it. A port of Noli's `desktop_update/channel.rs`.
 */
import * as NodeFS from "node:fs";
import * as NodeFSP from "node:fs/promises";
import * as NodePath from "node:path";

import type { DesktopUpdateInstallChannel } from "@noli/contracts";
import { currentUpdateTarget, type UpdateTarget } from "@noli/shared/updateManifest";
import { msg } from "gt-i18n";

import { m } from "../i18n/messages.ts";

/** The package format this build replaces in place. */
export type UpdatePackage = "appimage" | "mac-app";

export interface UpdateInstall {
  readonly package: UpdatePackage;
  /** The outer AppImage file or the `.app` bundle. */
  readonly root: string;
  /** The running executable: the AppImage itself, or the binary inside `root`. */
  readonly executable: string;
}

export type UpdateChannel =
  | { readonly kind: "self"; readonly install: UpdateInstall; readonly requiresAdmin: boolean }
  | { readonly kind: "link"; readonly reason: string }
  | { readonly kind: "managed"; readonly reason: string };

export type InstallAccess =
  | "writable"
  | "needs-admin"
  | "invalid"
  | "read-only-file"
  | "read-only-parent"
  | "translocated"
  | "read-only-volume";

export const backupName = (pkg: UpdatePackage) =>
  pkg === "appimage" ? "previous.AppImage" : "previous.app";

export const channelView = (channel: UpdateChannel): DesktopUpdateInstallChannel =>
  channel.kind === "self"
    ? { kind: "self", requiresAdmin: channel.requiresAdmin }
    : { kind: channel.kind, reason: channel.reason };

/** Shown until startup detection finishes; resolved when called, in the language on screen. */
export const determiningChannel = (): UpdateChannel => ({
  kind: "link",
  reason: m(msg("Noli is determining how this build was installed.")),
});

/** Startup facts detection needs, captured without filesystem work. */
export interface InstallProbe {
  readonly platform: NodeJS.Platform;
  readonly arch: string;
  readonly isPackaged: boolean;
  /** `$APPIMAGE`, set by the AppImage runtime. */
  readonly appImagePath: string | null;
  readonly executablePath: string;
  /** Set when the managed policy turns updates off or cannot be read. */
  readonly managedReason: string | null;
}

export interface DetectedInstall {
  readonly target: UpdateTarget | null;
  readonly channel: UpdateChannel;
  /** The recognised installation even when it cannot self-install; its journal may need recovery. */
  readonly install: UpdateInstall | null;
}

/** The package this platform's packaged build ships as; null for source builds. */
const expectedPackage = (probe: Pick<InstallProbe, "platform" | "isPackaged" | "appImagePath">) => {
  if (!probe.isPackaged) return null;
  if (probe.platform === "darwin") return "mac-app" as const;
  // Noli ships no desktop .deb: a packaged Linux build without `$APPIMAGE` is someone else's package.
  if (probe.platform === "linux" && probe.appImagePath !== null) return "appimage" as const;
  return "other" as const;
};

/** Pure classification, so every refusal reason is testable without an install. */
export function classify(input: {
  readonly expected: UpdatePackage | "other" | null;
  readonly target: UpdateTarget | null;
  readonly flatpak: boolean;
  readonly managedReason: string | null;
  readonly located: { readonly install: UpdateInstall; readonly access: InstallAccess } | null;
}): UpdateChannel {
  if (input.flatpak) {
    return {
      kind: "managed",
      reason: m(
        msg`This installation is managed by Flatpak. Install the Noli Flatpak bundle with ${{ command: "flatpak install" }}.`,
      ),
    };
  }
  if (input.managedReason !== null) return { kind: "managed", reason: input.managedReason };
  if (input.expected === null) {
    return {
      kind: "link",
      reason: m(msg("This is a development or source build. Open the release to download Noli.")),
    };
  }
  if (input.expected === "other") {
    return {
      kind: "link",
      reason: m(
        msg(
          "This install target does not support in-app installation. Use its package manager or the release page.",
        ),
      ),
    };
  }
  if (input.target === null) {
    return {
      kind: "link",
      reason: m(msg("This platform has no in-app updates. Use the installer on the release page.")),
    };
  }
  const unlocated =
    input.expected === "appimage"
      ? m(msg("Noli did not start from an outer AppImage file."))
      : m(
          msg`Noli did not start from its app bundle. Open ${{ bundle: "Noli.app" }}, then check again.`,
        );
  const located = input.located;
  if (located === null || located.install.package !== input.expected) {
    return { kind: "link", reason: unlocated };
  }
  switch (located.access) {
    case "writable":
      return { kind: "self", install: located.install, requiresAdmin: false };
    case "needs-admin":
      return { kind: "self", install: located.install, requiresAdmin: true };
    case "read-only-file":
      return {
        kind: "link",
        reason: m(
          msg("The outer AppImage is read-only. Download the release and replace it manually."),
        ),
      };
    case "read-only-parent":
      return {
        kind: "link",
        reason: m(
          msg("The AppImage directory is read-only. Download the release and replace it manually."),
        ),
      };
    case "translocated":
      return {
        kind: "link",
        reason: m(
          msg(
            "macOS is running Noli from a temporary copy. Move Noli to your Applications folder, open it from there, then update.",
          ),
        ),
      };
    case "read-only-volume":
      return {
        kind: "link",
        reason: m(
          msg(
            "Noli is running from a read-only volume such as its disk image. Copy Noli to your Applications folder, open it from there, then update.",
          ),
        ),
      };
    case "invalid":
      return { kind: "link", reason: unlocated };
  }
}

/** `…/Noli.app/Contents/MacOS/Noli` → `…/Noli.app`. */
export function appBundle(executable: string): string | null {
  const macos = NodePath.dirname(executable);
  if (NodePath.basename(macos) !== "MacOS") return null;
  const contents = NodePath.dirname(macos);
  if (NodePath.basename(contents) !== "Contents") return null;
  const bundle = NodePath.dirname(contents);
  return NodePath.extname(bundle) === ".app" ? bundle : null;
}

const accessible = (path: string, mode: number) =>
  NodeFSP.access(path, mode).then(
    () => null,
    (error: NodeJS.ErrnoException) => error.code ?? "EACCES",
  );

/** The last component can be missing after an interrupted replacement. */
async function canonicalLocation(path: string): Promise<string | null> {
  if (!NodePath.isAbsolute(path)) return null;
  try {
    return await NodeFSP.realpath(path);
  } catch {
    try {
      return NodePath.join(await NodeFSP.realpath(NodePath.dirname(path)), NodePath.basename(path));
    } catch {
      return null;
    }
  }
}

export async function locateAppImage(
  appImagePath: string,
  uid: number = process.getuid?.() ?? -1,
): Promise<{ readonly install: UpdateInstall; readonly access: InstallAccess } | null> {
  const path = await canonicalLocation(appImagePath);
  if (path === null) return null;
  const install: UpdateInstall = { package: "appimage", root: path, executable: path };
  const access = await (async (): Promise<InstallAccess> => {
    const file = await NodeFSP.stat(path).catch(() => null);
    if (file === null || !file.isFile()) return "invalid";
    const dir = NodePath.dirname(path);
    const parent = await NodeFSP.stat(dir).catch(() => null);
    if (parent === null) return "invalid";
    if ((file.mode & 0o222) === 0 || (await accessible(path, NodeFS.constants.W_OK)) !== null) {
      return "read-only-file";
    }
    const stickyParent =
      (parent.mode & 0o1000) !== 0 && uid !== 0 && uid !== file.uid && uid !== parent.uid;
    if (
      stickyParent ||
      (parent.mode & 0o222) === 0 ||
      (await accessible(dir, NodeFS.constants.W_OK | NodeFS.constants.X_OK)) !== null
    ) {
      return "read-only-parent";
    }
    return "writable";
  })();
  return { install, access };
}

export async function locateMacApp(
  executablePath: string,
): Promise<{ readonly install: UpdateInstall; readonly access: InstallAccess } | null> {
  const executable = await NodeFSP.realpath(executablePath).catch(() => null);
  if (executable === null) return null;
  const root = appBundle(executable);
  if (root === null) return null;
  const install: UpdateInstall = { package: "mac-app", root, executable };
  const access = await (async (): Promise<InstallAccess> => {
    // Gatekeeper runs a quarantined app from a randomized read-only copy.
    if (root.split(NodePath.sep).includes("AppTranslocation")) return "translocated";
    const bundle = await NodeFSP.lstat(root).catch(() => null);
    if (bundle === null || !bundle.isDirectory()) return "invalid";
    const mode = NodeFS.constants.W_OK | NodeFS.constants.X_OK;
    const [bundleAccess, parentAccess] = await Promise.all([
      accessible(root, mode),
      accessible(NodePath.dirname(root), mode),
    ]);
    // access(2) reports a read-only file system before permissions.
    if (bundleAccess === "EROFS" || parentAccess === "EROFS") return "read-only-volume";
    return bundleAccess === null && parentAccess === null ? "writable" : "needs-admin";
  })();
  return { install, access };
}

export async function detectInstall(probe: InstallProbe): Promise<DetectedInstall> {
  const expected = expectedPackage(probe);
  const target =
    probe.platform === "linux"
      ? currentUpdateTarget(probe.platform, probe.arch, "appimage")
      : probe.platform === "darwin"
        ? currentUpdateTarget(probe.platform, probe.arch, "app")
        : null;
  // The fork releases only these two systems (port plan, section 9); others stay link-only.
  const shipped =
    target === "linux-x86_64-appimage" || target === "darwin-aarch64-app" ? target : null;
  const located =
    expected === "appimage" && probe.appImagePath !== null
      ? await locateAppImage(probe.appImagePath)
      : expected === "mac-app"
        ? await locateMacApp(probe.executablePath)
        : null;
  const flatpak =
    probe.platform === "linux" &&
    (await NodeFSP.access("/.flatpak-info").then(
      () => true,
      () => false,
    ));
  return {
    target: shipped,
    channel: classify({
      expected,
      target: shipped,
      flatpak,
      managedReason: probe.managedReason,
      located,
    }),
    install: located?.install ?? null,
  };
}

/** Device, inode, size and modification time of the running executable. */
export interface FileIdentity {
  readonly dev: bigint;
  readonly ino: bigint;
  readonly size: bigint;
  readonly mtimeNs: bigint;
}

/** Identifies the running executable, so a replacement made outside Noli is never overwritten. */
export async function fileIdentity(path: string): Promise<FileIdentity | null> {
  const stat = await NodeFSP.lstat(path, { bigint: true }).catch(() => null);
  if (stat === null || !stat.isFile()) return null;
  return { dev: stat.dev, ino: stat.ino, size: stat.size, mtimeNs: stat.mtimeNs };
}

export const sameIdentity = (a: FileIdentity | null, b: FileIdentity | null) =>
  a !== null &&
  b !== null &&
  a.dev === b.dev &&
  a.ino === b.ino &&
  a.size === b.size &&
  a.mtimeNs === b.mtimeNs;

export const sameInstall = (a: UpdateInstall | null, b: UpdateInstall | null) =>
  a !== null &&
  b !== null &&
  a.package === b.package &&
  a.root === b.root &&
  a.executable === b.executable;
