// oxlint-disable effecttsgo/node-builtin-import -- These adapter tests replace a fake AppImage in a temp dir.
import * as NodeFSP from "node:fs/promises";
import * as NodeOS from "node:os";
import * as NodePath from "node:path";

import { afterEach, describe, expect, it } from "vite-plus/test";

import { relaunchArguments } from "../app/DesktopLifecycle.ts";
import { getDesktopScheme } from "../electron/ElectronProtocol.ts";
import { withoutAsar } from "./UpdateAsar.ts";
import { fileIdentity, type UpdateInstall } from "./UpdateChannel.ts";
import {
  failHandoff,
  filesMatch,
  handoff,
  installError,
  placeAppImage,
  relaunchCommand,
  sameTeam,
} from "./UpdateInstall.ts";
import { Journal, uuidV7 } from "./UpdateJournal.ts";

const temps: Array<string> = [];
afterEach(async () => {
  for (const dir of temps.splice(0)) await NodeFSP.rm(dir, { recursive: true, force: true });
});

async function fixture() {
  const dir = await NodeFSP.mkdtemp(NodePath.join(NodeOS.tmpdir(), "noli-update-install-"));
  temps.push(dir);
  const path = NodePath.join(dir, "Noli.AppImage");
  await NodeFSP.writeFile(path, "old executable", { mode: 0o755 });
  const install: UpdateInstall = { package: "appimage", root: path, executable: path };
  const journal = Journal.for(install, null, "linux")!;
  return { dir, path, install, journal, identity: await fileIdentity(path) };
}

const exists = (path: string) =>
  NodeFSP.lstat(path).then(
    () => true,
    () => false,
  );

describe("AppImage install", () => {
  it("swaps a verified payload in place and records the handoff with a backup", async () => {
    const { dir, path, install, journal, identity } = await fixture();
    const staged = await (await journal.lock()).stage();
    await NodeFSP.writeFile(staged.path, "new executable");
    const replacement = await placeAppImage(staged.path, install);
    expect(NodePath.dirname(replacement.path)).toBe(dir);

    const id = uuidV7();
    const { lock, attempt } = await handoff({
      staged,
      replacement,
      install,
      identity,
      attemptId: id,
      offerId: "offer",
      fromVersion: "1.0.0",
      toVersion: "2.0.0",
      redetect: async () => install,
    });
    await lock.release();

    expect(await NodeFSP.readFile(path, "utf8")).toBe("new executable");
    expect((await NodeFSP.stat(path)).mode & 0o111).not.toBe(0);
    expect(await NodeFSP.readFile(attempt.backup_path, "utf8")).toBe("old executable");
    expect(await journal.read()).toMatchObject({
      id,
      phase: "handoff",
      from_version: "1.0.0",
      to_version: "2.0.0",
    });
    // Nothing but the AppImage and its journal remains beside it.
    expect((await NodeFSP.readdir(dir)).toSorted()).toEqual(
      [".Noli.AppImage.noli-update", "Noli.AppImage"].toSorted(),
    );
  });

  it("refuses to overwrite an image replaced while Noli was open", async () => {
    const { path, install, journal, identity } = await fixture();
    const staged = await (await journal.lock()).stage();
    await NodeFSP.writeFile(staged.path, "new executable");
    const replacement = await placeAppImage(staged.path, install);
    await NodeFSP.writeFile(path, "replaced by someone else");

    await expect(
      handoff({
        staged,
        replacement,
        install,
        identity,
        attemptId: uuidV7(),
        offerId: "offer",
        fromVersion: "1.0.0",
        toVersion: "2.0.0",
        redetect: async () => install,
      }),
    ).rejects.toMatchObject({ stage: "install" });
    expect(await NodeFSP.readFile(path, "utf8")).toBe("replaced by someone else");
    expect(await journal.read()).toBeNull();
    await replacement.discard();
  });

  it("refuses when the install moved since startup", async () => {
    const { install, journal, identity } = await fixture();
    const staged = await (await journal.lock()).stage();
    const replacement = await placeAppImage(staged.path, install);
    await expect(
      handoff({
        staged,
        replacement,
        install,
        identity,
        attemptId: uuidV7(),
        offerId: "offer",
        fromVersion: "1.0.0",
        toVersion: "2.0.0",
        redetect: async () => null,
      }),
    ).rejects.toThrow(/install location changed/);
    await replacement.discard();
    await staged.discard();
  });

  it("is retryable after a failed swap only when the previous image is intact", async () => {
    for (const restored of [true, false]) {
      const { dir, path, journal } = await fixture();
      const lock = await journal.lock();
      const attempt = await lock.start(uuidV7(), "offer", "1.0.0", "1.1.0");
      if (!restored) {
        await NodeFSP.rm(path);
        await NodeFSP.writeFile(path, "partial replacement");
      }
      const intact = await filesMatch(path, attempt.backup_path);
      expect(intact).toBe(restored);
      const error = await failHandoff(
        lock,
        attempt,
        installError("install", "Replacement failed"),
        intact,
      );
      await lock.release();
      expect(error.unresolved).toBe(!restored);
      expect((await journal.read())?.phase).toBe(restored ? undefined : "interrupted");
      if (restored) {
        expect(await exists(attempt.backup_path)).toBe(false);
        expect(await NodeFSP.readdir(dir)).toEqual(["Noli.AppImage"]);
      } else {
        expect(await NodeFSP.readFile(attempt.backup_path, "utf8")).toBe("old executable");
        expect(error.recovery?.message).toContain("review recovery");
      }
    }
  });
});

describe("relaunchCommand", () => {
  const install: UpdateInstall = {
    package: "appimage",
    root: "/opt/apps/Noli.AppImage",
    executable: "/opt/apps/Noli.AppImage",
  };
  const env = {
    APPIMAGE: "/opt/apps/Noli.AppImage",
    APPDIR: "/tmp/.mount_Noli",
    ARGV0: "Noli.AppImage",
    OWD: "/home/u/projects",
    PATH: "/tmp/.mount_Noli/usr/bin:/usr/bin",
    HOME: "/home/u",
  };
  // What the lifecycle's own relaunch keeps from this argv: the switches, not the app link.
  const switches = relaunchArguments(
    [
      "/tmp/.mount_Noli/noli",
      "--no-sandbox",
      "--password-store=basic",
      "--ozone-platform=wayland",
      `${getDesktopScheme(false)}://thread/1`,
    ],
    false,
  );

  it("keeps the launch switches and drops the app link that started this run", () => {
    expect(switches).toEqual([
      "--no-sandbox",
      "--password-store=basic",
      "--ozone-platform=wayland",
    ]);
  });

  it("drops the AppImage runtime, closes inherited descriptors and starts in the launch folder", () => {
    const command = relaunchCommand(install, env, 4242, true, switches);
    expect(command.command).toBe("bash");
    expect(command.args[0]).toBe("-p");
    expect(command.args[2]).toContain("kill -0 4242");
    expect(command.args[2]).toContain("/proc/self/fd/*");
    // bash's $0, then the AppImage and the switches it is started with.
    expect(command.args.slice(3)).toEqual([install.executable, install.executable, ...switches]);
    expect(command.cwd).toBe("/home/u/projects");
    for (const key of ["APPIMAGE", "APPDIR", "ARGV0", "OWD"]) {
      expect(command.env[key]).toBeUndefined();
    }
    expect(command.env.PATH).toBe("/usr/bin");
    expect(command.env.HOME).toBe("/home/u");
  });

  it("falls back to the AppImage's folder without a usable launch folder", () => {
    expect(relaunchCommand(install, env, 1, false, []).cwd).toBe("/opt/apps");
    expect(relaunchCommand(install, { ...env, OWD: "relative" }, 1, true, []).cwd).toBe(
      "/opt/apps",
    );
  });

  it("reopens a swapped macOS bundle as a new app with the same switches", () => {
    const mac: UpdateInstall = {
      package: "mac-app",
      root: "/Applications/Noli.app",
      executable: "/Applications/Noli.app/Contents/MacOS/Noli",
    };
    const command = relaunchCommand(mac, { HOME: "/Users/u" }, 7, false, ["--no-sandbox"]);
    expect(command.args[1]).toContain('exec /usr/bin/open -n "$bundle" --args "$@"');
    expect(command.args.slice(3)).toEqual(["/Applications/Noli.app", "--no-sandbox"]);
  });
});

describe("sameTeam", () => {
  it.each([
    ["TEAM000001", "TEAM000001", false, true],
    ["TEAM000001", "TEAM000001", true, true],
    ["TEAM000001", "TEAM000002", true, false],
    ["TEAM000001", null, false, false],
    ["TEAM000001", null, true, false],
    [null, "TEAM000001", true, false],
    [null, null, false, false],
    [null, null, true, true],
  ] as const)("running %s, update %s, qualification %s: %s", (running, next, qualify, allowed) => {
    expect(sameTeam(running, next, qualify)).toBe(allowed);
  });
});

describe("withoutAsar", () => {
  const host = process as { noAsar?: boolean };

  it("keeps asar handling off until the last overlapping bundle operation ends", async () => {
    const first = Promise.withResolvers<void>();
    const second = Promise.withResolvers<void>();
    const a = withoutAsar(() => first.promise);
    const b = withoutAsar(() => second.promise);
    expect(host.noAsar).toBe(true);
    first.resolve();
    await a;
    expect(host.noAsar).toBe(true);
    second.resolve();
    await b;
    expect(host.noAsar).toBeUndefined();
  });

  it("restores asar handling when the operation fails", async () => {
    await expect(withoutAsar(() => Promise.reject(new Error("boom")))).rejects.toThrow("boom");
    expect(host.noAsar).toBeUndefined();
  });
});
