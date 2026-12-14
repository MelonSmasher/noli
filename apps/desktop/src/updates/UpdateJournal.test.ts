// oxlint-disable effecttsgo/node-builtin-import -- These adapter tests exercise the journal's real files, locks and permissions in a temp dir.
import * as NodeFSP from "node:fs/promises";
import * as NodeOS from "node:os";
import * as NodePath from "node:path";

import { afterEach, describe, expect, it } from "vite-plus/test";

import type { UpdateInstall } from "./UpdateChannel.ts";
import { type Attempt, Journal, uuidV7 } from "./UpdateJournal.ts";

const temps: Array<string> = [];
const tempDir = async () => {
  const dir = await NodeFSP.mkdtemp(NodePath.join(NodeOS.tmpdir(), "noli-update-journal-"));
  temps.push(dir);
  return dir;
};

afterEach(async () => {
  for (const dir of temps.splice(0)) await NodeFSP.rm(dir, { recursive: true, force: true });
});

const appImage = (path: string): UpdateInstall => ({
  package: "appimage",
  root: path,
  executable: path,
});
const journalFor = (path: string) => Journal.for(appImage(path), null, "linux")!;
const exists = (path: string) =>
  NodeFSP.lstat(path).then(
    () => true,
    () => false,
  );

describe("Journal", () => {
  it("keeps one installer per AppImage and survives a new coordinator", async () => {
    const dir = await tempDir();
    const install = NodePath.join(dir, "Noli.AppImage");
    await NodeFSP.writeFile(install, "old");
    const first = journalFor(install);
    const second = journalFor(install);
    expect(first.path).toBe(NodePath.join(dir, ".Noli.AppImage.noli-update"));

    const guard = await first.lock();
    expect((await NodeFSP.stat(first.path)).mode & 0o777).toBe(0o700);
    await expect(second.lock()).rejects.toMatchObject({ code: "EWOULDBLOCK" });

    const attempt = await guard.start(uuidV7(), "offer", "1.0.0", "1.1.0");
    await guard.release();
    const next = await second.lock();
    expect((await next.read())?.id).toBe(attempt.id);

    const failed: Attempt = { ...attempt, phase: "health_failed" };
    await next.write(failed);
    await next.complete(failed, false);
    await next.release();
    expect(await first.read()).toBeNull();
    expect(await NodeFSP.readFile(attempt.backup_path, "utf8")).toBe("old");
  });

  it("writes attempt.json with Noli's fields, atomically", async () => {
    const dir = await tempDir();
    const install = NodePath.join(dir, "Noli.AppImage");
    await NodeFSP.writeFile(install, "old");
    const journal = journalFor(install);
    const lock = await journal.lock();
    const attempt = await lock.start(uuidV7(), "offer", "1.0.0", "1.1.0");

    const raw = JSON.parse(
      await NodeFSP.readFile(NodePath.join(journal.path, "attempt.json"), "utf8"),
    );
    expect(Object.keys(raw).toSorted()).toEqual(
      [
        "backup_path",
        "from_version",
        "id",
        "install_path",
        "message",
        "offer_id",
        "phase",
        "pid",
        "started_ms",
        "to_version",
        "updated_ms",
      ].toSorted(),
    );
    expect(raw).toMatchObject({
      phase: "handoff",
      install_path: install,
      backup_path: NodePath.join(journal.path, attempt.id, "previous.AppImage"),
      message: null,
    });
    await lock.write({ ...attempt, phase: "confirming" });
    expect((await journal.read())?.phase).toBe("confirming");
    // Only the lock, the attempt and its backup folder: no temp file is left behind.
    expect((await NodeFSP.readdir(journal.path)).toSorted()).toEqual(
      [attempt.id, "attempt.json", "install.lock"].toSorted(),
    );

    await lock.complete(attempt, true);
    await lock.release();
    expect(await exists(journal.path)).toBe(false);
  });

  it("refuses an attempt whose paths do not match this install", async () => {
    const dir = await tempDir();
    const install = NodePath.join(dir, "Noli.AppImage");
    await NodeFSP.writeFile(install, "old");
    const journal = journalFor(install);
    const lock = await journal.lock();
    const attempt = await lock.start(uuidV7(), "offer", "1.0.0", "1.1.0");
    await lock.write({ ...attempt, backup_path: "/elsewhere/previous.AppImage" });
    await expect(journal.read()).rejects.toMatchObject({ code: "EINVAL" });
    await lock.release();
  });

  it("sweeps stale staging only while no installer holds the lock", async () => {
    const dir = await tempDir();
    const journal = journalFor(NodePath.join(dir, "Noli.AppImage"));
    const staged = await (await journal.lock()).stage();
    const stale = NodePath.join(journal.path, "staging-abandoned");
    await NodeFSP.mkdir(stale);

    await journal.cleanStaging();
    expect(await exists(staged.path)).toBe(true);
    expect(await exists(stale)).toBe(true);

    await (await staged.close()).release();
    await journal.cleanStaging();
    expect(await exists(stale)).toBe(false);
    expect(await exists(journal.path)).toBe(false);
  });

  it("never lets a folder that cannot be private fence later launches", async () => {
    const dir = await tempDir();
    const journal = journalFor(NodePath.join(dir, "Noli.AppImage"));
    // What an exFAT or NTFS mount reports after a 0700 mkdir.
    await NodeFSP.mkdir(journal.path, { mode: 0o755 });
    await NodeFSP.chmod(journal.path, 0o755);
    expect(await journal.read()).toBeNull();
    await expect(journal.lock()).rejects.toMatchObject({ code: "EACCES" });
    await NodeFSP.writeFile(NodePath.join(journal.path, "attempt.json"), "{}");
    await expect(journal.read()).rejects.toMatchObject({ code: "EACCES" });
  });

  it("keeps a bundle's journal in app data and backs up the whole bundle", async () => {
    const dir = await tempDir();
    const root = NodePath.join(dir, "Applications", "Noli.app");
    await NodeFSP.mkdir(NodePath.join(root, "Contents", "MacOS"), { recursive: true });
    await NodeFSP.writeFile(NodePath.join(root, "Contents", "MacOS", "Noli"), "old app");
    const install: UpdateInstall = {
      package: "mac-app",
      root,
      executable: NodePath.join(root, "Contents", "MacOS", "Noli"),
    };
    const data = NodePath.join(dir, "app-data");
    expect(Journal.for(install, null, "linux")).toBeNull();
    const journal = Journal.for(install, data, "linux")!;
    expect(journal.path.startsWith(NodePath.join(data, "desktop-updates"))).toBe(true);
    expect(await journal.read()).toBeNull();
    expect(await exists(data)).toBe(false);

    const lock = await journal.lock();
    const attempt = await lock.start(uuidV7(), "offer", "1.0.0", "1.1.0");
    await NodeFSP.writeFile(NodePath.join(root, "Contents", "MacOS", "Noli"), "new app");
    expect(
      await NodeFSP.readFile(
        NodePath.join(attempt.backup_path, "Contents", "MacOS", "Noli"),
        "utf8",
      ),
    ).toBe("old app");

    // A copy a crash interrupted before it was recorded is swept; an acknowledged backup stays.
    const interrupted = NodePath.join(journal.path, `staging-backup-${uuidV7()}`);
    await NodeFSP.mkdir(NodePath.join(interrupted, "previous.app"), { recursive: true });
    await lock.complete(attempt, false);
    await lock.release();
    await journal.cleanStaging();
    expect(await exists(interrupted)).toBe(false);
    expect(await exists(attempt.backup_path)).toBe(true);

    // A backup that fails leaves nothing unrecorded behind.
    await NodeFSP.rm(root, { recursive: true });
    const retry = await journal.lock();
    await expect(retry.start(uuidV7(), "offer", "1.0.0", "1.1.0")).rejects.toBeDefined();
    expect((await NodeFSP.readdir(journal.path)).toSorted()).toEqual(
      [attempt.id, "install.lock"].toSorted(),
    );
    await retry.release();
  });
});
