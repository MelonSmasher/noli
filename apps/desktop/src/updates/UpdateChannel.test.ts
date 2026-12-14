// oxlint-disable effecttsgo/node-builtin-import -- These adapter tests build real AppImage files and folders in a temp dir.
import * as NodeFSP from "node:fs/promises";
import * as NodeOS from "node:os";
import * as NodePath from "node:path";

import { afterEach, describe, expect, it } from "vite-plus/test";

import {
  appBundle,
  classify,
  fileIdentity,
  type InstallAccess,
  locateAppImage,
  sameIdentity,
  type UpdateInstall,
} from "./UpdateChannel.ts";

const temps: Array<string> = [];
const tempDir = async () => {
  const dir = await NodeFSP.mkdtemp(NodePath.join(NodeOS.tmpdir(), "noli-update-channel-"));
  temps.push(dir);
  return dir;
};

afterEach(async () => {
  for (const dir of temps.splice(0)) {
    await NodeFSP.chmod(dir, 0o700).catch(() => undefined);
    await NodeFSP.rm(dir, { recursive: true, force: true });
  }
});

const appImage: UpdateInstall = {
  package: "appimage",
  root: "/tmp/Noli.AppImage",
  executable: "/tmp/Noli.AppImage",
};
const macApp: UpdateInstall = {
  package: "mac-app",
  root: "/Applications/Noli.app",
  executable: "/Applications/Noli.app/Contents/MacOS/Noli",
};

const base = {
  expected: "appimage" as const,
  target: "linux-x86_64-appimage" as const,
  flatpak: false,
  managedReason: null,
  located: { install: appImage, access: "writable" as InstallAccess },
};

describe("classify", () => {
  it("lets only a writable, supported outer AppImage install itself", () => {
    expect(classify(base)).toEqual({ kind: "self", install: appImage, requiresAdmin: false });
    expect(classify({ ...base, expected: null }).kind).toBe("link");
    expect(classify({ ...base, expected: "other" }).kind).toBe("link");
    expect(classify({ ...base, target: null }).kind).toBe("link");
    expect(classify({ ...base, located: null }).kind).toBe("link");
    for (const access of ["read-only-file", "read-only-parent", "invalid"] as const) {
      expect(classify({ ...base, located: { install: appImage, access } }).kind).toBe("link");
    }
  });

  it("reports Flatpak and an updates-off policy as managed", () => {
    const flatpak = classify({ ...base, flatpak: true });
    expect(flatpak.kind).toBe("managed");
    expect(flatpak.kind === "managed" && flatpak.reason).toContain("flatpak install");
    expect(classify({ ...base, managedReason: "Acme manages Noli updates." })).toEqual({
      kind: "managed",
      reason: "Acme manages Noli updates.",
    });
  });

  it("asks for an administrator only for a macOS bundle the user cannot write", () => {
    const mac = { ...base, expected: "mac-app" as const, target: "darwin-aarch64-app" as const };
    expect(classify({ ...mac, located: { install: macApp, access: "writable" } })).toEqual({
      kind: "self",
      install: macApp,
      requiresAdmin: false,
    });
    expect(classify({ ...mac, located: { install: macApp, access: "needs-admin" } })).toEqual({
      kind: "self",
      install: macApp,
      requiresAdmin: true,
    });
    for (const [access, words] of [
      ["translocated", "temporary copy"],
      ["read-only-volume", "disk image"],
      ["invalid", "app bundle"],
    ] as const) {
      const channel = classify({ ...mac, located: { install: macApp, access } });
      expect(channel.kind === "link" && channel.reason).toContain(words);
    }
    // Never hand a bundle to another package's installer.
    expect(classify({ ...mac, located: { install: appImage, access: "writable" } }).kind).toBe(
      "link",
    );
  });
});

describe("appBundle", () => {
  it("requires the standard bundle layout", () => {
    expect(appBundle("/Applications/Noli.app/Contents/MacOS/Noli")).toBe("/Applications/Noli.app");
    expect(appBundle("/Users/u/noli/out/Noli")).toBeNull();
    expect(appBundle("/Applications/Noli/Contents/MacOS/Noli")).toBeNull();
  });
});

describe("locateAppImage", () => {
  it("needs a writable file in a writable folder", async () => {
    const dir = await tempDir();
    const path = NodePath.join(dir, "Noli.AppImage");
    await NodeFSP.writeFile(path, "image", { mode: 0o755 });
    expect((await locateAppImage(path))?.access).toBe("writable");

    await NodeFSP.chmod(path, 0o555);
    expect((await locateAppImage(path))?.access).toBe("read-only-file");

    await NodeFSP.chmod(path, 0o755);
    await NodeFSP.chmod(dir, 0o555);
    expect((await locateAppImage(path))?.access).toBe("read-only-parent");
  });

  it("refuses a sticky folder owned by someone else", async () => {
    const dir = await tempDir();
    const path = NodePath.join(dir, "Noli.AppImage");
    await NodeFSP.writeFile(path, "image", { mode: 0o755 });
    await NodeFSP.chmod(dir, 0o1777);
    const stat = await NodeFSP.stat(path);
    expect((await locateAppImage(path, stat.uid + 1))?.access).not.toBe("writable");
  });
});

describe("fileIdentity", () => {
  it("rejects an in-place rewrite and a replacement of the admitted image", async () => {
    const dir = await tempDir();
    const path = NodePath.join(dir, "Noli.AppImage");
    await NodeFSP.writeFile(path, "old executable");
    const admitted = await fileIdentity(path);
    expect(sameIdentity(admitted, await fileIdentity(path))).toBe(true);

    await NodeFSP.writeFile(path, "mutated executable");
    expect(sameIdentity(admitted, await fileIdentity(path))).toBe(false);

    const rewritten = await fileIdentity(path);
    const replacement = NodePath.join(dir, "replacement");
    await NodeFSP.writeFile(replacement, "mutated executable");
    await NodeFSP.rename(replacement, path);
    expect(sameIdentity(rewritten, await fileIdentity(path))).toBe(false);
  });
});
