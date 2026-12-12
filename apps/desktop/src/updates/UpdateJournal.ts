// @effect-diagnostics nodeBuiltinImport:off -- The journal needs flock, fsync, link and atomic renames at the adapter boundary.
// @effect-diagnostics globalDate:off -- Journal timestamps are wall-clock records read by the next process.
/**
 * Install-path ownership and the durable handoff record. A port of Noli's
 * `desktop_update/journal.rs`: same folder layout, phases and `attempt.json` fields, so its
 * recovery documentation applies unchanged. The lock serializes processes, not windows; the
 * journal keeps fencing installers after the old process exits.
 */
import * as NodeChildProcess from "node:child_process";
import * as NodeCrypto from "node:crypto";
import * as NodeFS from "node:fs";
import * as NodeFSP from "node:fs/promises";
import * as NodePath from "node:path";
import * as NodeUtil from "node:util";

import * as Schema from "effect/Schema";
import { msg } from "gt-i18n";

import { m } from "../i18n/messages.ts";

import { withoutAsar } from "./UpdateAsar.ts";
import { backupName, type UpdateInstall, type UpdatePackage } from "./UpdateChannel.ts";

const execFile = NodeUtil.promisify(NodeChildProcess.execFile);

export const DOCS_URL =
  "https://github.com/MelonSmasher/noli/blob/main/docs/desktop-updates.md#recovery";

export const AttemptPhase = Schema.Literals([
  "handoff",
  "confirming",
  "interrupted",
  "relaunch_failed",
  "health_failed",
]);
export type AttemptPhase = typeof AttemptPhase.Type;

export type RecoveryPhase = Extract<
  AttemptPhase,
  "interrupted" | "relaunch_failed" | "health_failed"
>;

export const isRecoveryPhase = (phase: AttemptPhase): phase is RecoveryPhase =>
  phase === "interrupted" || phase === "relaunch_failed" || phase === "health_failed";

/** `attempt.json`, with Noli's snake_case field names. */
export const Attempt = Schema.Struct({
  id: Schema.String,
  offer_id: Schema.String,
  from_version: Schema.String,
  to_version: Schema.String,
  install_path: Schema.String,
  backup_path: Schema.String,
  phase: AttemptPhase,
  message: Schema.NullOr(Schema.String),
  started_ms: Schema.Number,
  updated_ms: Schema.Number,
  pid: Schema.Number,
});
export type Attempt = typeof Attempt.Type;

export class JournalError extends Schema.TaggedError<JournalError>()("JournalError", {
  code: Schema.Literals(["ENOENT", "EACCES", "EWOULDBLOCK", "EINVAL"]),
  message: Schema.String,
}) {}

export const isJournalError = Schema.is(JournalError);

const isErrno = (error: unknown, ...codes: ReadonlyArray<string>) =>
  typeof error === "object" &&
  error !== null &&
  "code" in error &&
  typeof error.code === "string" &&
  codes.includes(error.code);

/** RFC 9562 version 7: sortable by creation time, like Noli's `Uuid::now_v7`. */
export function uuidV7(nowMs: number = Date.now()): string {
  const bytes = NodeCrypto.randomBytes(16);
  bytes.writeUIntBE(nowMs, 0, 6);
  bytes[6] = (bytes[6]! & 0x0f) | 0x70;
  bytes[8] = (bytes[8]! & 0x3f) | 0x80;
  const hex = bytes.toString("hex");
  return `${hex.slice(0, 8)}-${hex.slice(8, 12)}-${hex.slice(12, 16)}-${hex.slice(16, 20)}-${hex.slice(20)}`;
}

export async function syncDir(path: string): Promise<void> {
  const handle = await NodeFSP.open(path, "r");
  try {
    await handle.sync();
  } finally {
    await handle.close();
  }
}

export async function syncFile(path: string): Promise<void> {
  const handle = await NodeFSP.open(path, "r+");
  try {
    await handle.sync();
  } finally {
    await handle.close();
  }
}

type Flock = (fd: number) => boolean;
let flockPromise: Promise<Flock> | undefined;

// Node has no flock(2). Like Noli's, this lock is released by the kernel when its holder dies.
const loadFlock = (platform: NodeJS.Platform): Promise<Flock> =>
  (flockPromise ??= import("ffi-rs").then(({ DataType, load, open }) => {
    const library = "noli-update-flock";
    open({
      library,
      path: platform === "darwin" ? "/usr/lib/libSystem.B.dylib" : "libc.so.6",
    });
    const LOCK_EX = 2;
    const LOCK_NB = 4;
    return (fd) =>
      load({
        library,
        funcName: "flock",
        retType: DataType.I32,
        paramsType: [DataType.I32, DataType.I32],
        paramsValue: [fd, LOCK_EX | LOCK_NB],
      }) === 0;
  }));

const decodeAttempt = Schema.decodeUnknownOption(Schema.fromJsonString(Attempt));

function parseAttempt(json: string): Attempt {
  const attempt = decodeAttempt(json);
  if (attempt._tag === "None") {
    throw new JournalError({
      code: "EINVAL",
      message: m(msg("The desktop update journal is not valid.")),
    });
  }
  return attempt.value;
}

const removeIfPresent = (path: string) =>
  NodeFSP.rm(path, { recursive: true, force: true }).catch((error: unknown) => {
    if (!isErrno(error, "ENOENT")) throw error;
  });

export class Journal {
  readonly installPath: string;
  readonly path: string;
  readonly package: UpdatePackage;
  readonly platform: NodeJS.Platform;

  private constructor(install: UpdateInstall, path: string, platform: NodeJS.Platform) {
    this.installPath = install.root;
    this.path = path;
    this.package = install.package;
    this.platform = platform;
  }

  /**
   * An AppImage keeps its journal beside the real file, so every profile that runs it sees one
   * attempt. A macOS bundle's folder may not be writable; its journal lives in the app's data,
   * keyed by the canonical bundle path. `data` is that folder.
   */
  static for(
    install: UpdateInstall,
    data: string | null,
    platform: NodeJS.Platform,
  ): Journal | null {
    if (install.package === "appimage") {
      return new Journal(
        install,
        NodePath.join(
          NodePath.dirname(install.root),
          `.${NodePath.basename(install.root)}.noli-update`,
        ),
        platform,
      );
    }
    if (data === null) return null;
    const key = NodeCrypto.createHash("sha256")
      .update(install.root)
      .digest()
      .subarray(0, 8)
      .toString("hex");
    return new Journal(install, NodePath.join(data, "desktop-updates", key), platform);
  }

  backupPath(id: string): string {
    return NodePath.join(this.path, id, backupName(this.package));
  }

  /** Runs work that walks or removes a backup of the install; see `withoutAsar`. */
  bundleWork<T>(work: () => Promise<T>): Promise<T> {
    return this.package === "mac-app" ? withoutAsar(work) : work();
  }

  private async checkDir(): Promise<void> {
    let stat: NodeFS.Stats;
    try {
      stat = await NodeFSP.lstat(this.path);
    } catch (error) {
      if (isErrno(error, "ENOENT")) {
        throw new JournalError({
          code: "ENOENT",
          message: m(msg("The desktop update journal does not exist.")),
        });
      }
      throw error;
    }
    const uid = process.getuid?.();
    if (
      !stat.isDirectory() ||
      (uid !== undefined && stat.uid !== uid) ||
      (stat.mode & 0o077) !== 0
    ) {
      throw new JournalError({
        code: "EACCES",
        message: m(
          msg("The desktop update journal must be a private folder owned by the current user."),
        ),
      });
    }
  }

  /** Only an admitted installer creates the journal and its lock. */
  async lock(): Promise<LockedJournal> {
    if (this.package !== "appimage") {
      await NodeFSP.mkdir(NodePath.dirname(this.path), { recursive: true });
    }
    let created = true;
    try {
      await NodeFSP.mkdir(this.path, { mode: 0o700 });
    } catch (error) {
      if (!isErrno(error, "EEXIST")) throw error;
      created = false;
    }
    if (created) {
      try {
        await this.checkDir();
      } catch (error) {
        // A folder without Unix permissions (exFAT, CIFS) cannot hold private update files.
        // Leave nothing behind that fences later launches.
        await NodeFSP.rmdir(this.path).catch(() => undefined);
        if (isJournalError(error) && error.code === "EACCES") {
          throw new JournalError({
            code: "EACCES",
            message: m(
              msg(
                "This AppImage's folder can't hold private update files, for example on a drive without Unix permissions. Move Noli to a folder in your home directory, or download the update from the release page.",
              ),
            ),
          });
        }
        throw error;
      }
    }
    return this.openLock(true);
  }

  lockExisting(): Promise<LockedJournal> {
    return this.openLock(false);
  }

  private async openLock(create: boolean): Promise<LockedJournal> {
    await this.checkDir();
    const lockPath = NodePath.join(this.path, "install.lock");
    let handle: NodeFSP.FileHandle;
    try {
      handle = await NodeFSP.open(
        lockPath,
        create ? NodeFS.constants.O_RDWR | NodeFS.constants.O_CREAT : NodeFS.constants.O_RDWR,
        0o600,
      );
    } catch (error) {
      if (isErrno(error, "ENOENT")) {
        throw new JournalError({
          code: "ENOENT",
          message: m(msg("The desktop update lock does not exist.")),
        });
      }
      throw error;
    }
    try {
      const flock = await loadFlock(this.platform);
      if (!flock(handle.fd)) {
        throw new JournalError({
          code: "EWOULDBLOCK",
          message: m(msg("Another Noli process owns this installation's update.")),
        });
      }
      // Cleanup can unlink the lock while another process has it open but has not locked it
      // yet. Never treat that detached inode as the owner.
      const [opened, named] = await Promise.all([
        handle.stat({ bigint: true }),
        NodeFSP.lstat(lockPath, { bigint: true }).catch(() => null),
      ]);
      if (
        named === null ||
        !named.isFile() ||
        opened.dev !== named.dev ||
        opened.ino !== named.ino
      ) {
        throw new JournalError({
          code: "EWOULDBLOCK",
          message: m(msg("Another Noli process owns this installation's update.")),
        });
      }
    } catch (error) {
      await handle.close();
      throw error;
    }
    return new LockedJournal(this, handle);
  }

  async read(): Promise<Attempt | null> {
    try {
      await this.checkDir();
    } catch (error) {
      if (isJournalError(error) && error.code === "ENOENT") return null;
      // A folder that cannot be private never recorded an attempt.
      if (
        isJournalError(error) &&
        error.code === "EACCES" &&
        (await NodeFSP.lstat(NodePath.join(this.path, "attempt.json")).then(
          () => false,
          () => true,
        ))
      ) {
        return null;
      }
      throw error;
    }
    let json: string;
    try {
      json = await NodeFSP.readFile(NodePath.join(this.path, "attempt.json"), "utf8");
    } catch (error) {
      if (isErrno(error, "ENOENT")) return null;
      throw error;
    }
    const attempt = parseAttempt(json);
    if (
      attempt.backup_path !== this.backupPath(attempt.id) ||
      attempt.install_path !== this.installPath
    ) {
      throw new JournalError({
        code: "EINVAL",
        message: m(
          msg("The desktop update journal names paths that do not belong to this install."),
        ),
      });
    }
    return attempt;
  }

  /**
   * Removes payloads a crash left behind, only while no installer holds the lock. `sweep` runs
   * under the same lock when no attempt is recorded.
   */
  async cleanStaging(sweep?: () => Promise<void>): Promise<void> {
    let lock: LockedJournal;
    try {
      lock = await this.lockExisting();
    } catch (error) {
      if (isJournalError(error) && (error.code === "ENOENT" || error.code === "EWOULDBLOCK")) {
        return;
      }
      throw error;
    }
    try {
      for (const entry of await NodeFSP.readdir(this.path, { withFileTypes: true })) {
        if (entry.isDirectory() && entry.name.startsWith("staging-")) {
          await this.bundleWork(() =>
            NodeFSP.rm(NodePath.join(this.path, entry.name), { recursive: true, force: true }),
          );
        }
      }
      if (sweep !== undefined && (await this.read()) === null) await sweep();
      await lock.pruneEmpty();
    } finally {
      await lock.release();
    }
  }
}

export interface StagedPayload {
  readonly path: string;
  /** Removes the staging folder and keeps the lock. */
  readonly close: () => Promise<LockedJournal>;
  /** Removes the staging folder, prunes an empty journal and releases the lock. */
  readonly discard: () => Promise<void>;
}

export class LockedJournal {
  private released = false;
  readonly journal: Journal;
  private readonly handle: NodeFSP.FileHandle;

  constructor(journal: Journal, handle: NodeFSP.FileHandle) {
    this.journal = journal;
    this.handle = handle;
  }

  read(): Promise<Attempt | null> {
    return this.journal.read();
  }

  async release(): Promise<void> {
    if (this.released) return;
    this.released = true;
    await this.handle.close();
  }

  async stage(): Promise<StagedPayload> {
    const dir = await NodeFSP.mkdtemp(NodePath.join(this.journal.path, "staging-"));
    await NodeFSP.chmod(dir, 0o700);
    const path = NodePath.join(dir, "payload");
    await (await NodeFSP.open(path, "wx", 0o600)).close();
    let owned = true;
    return {
      path,
      close: async () => {
        if (!owned) throw new Error(m(msg("The update's staging folder is gone.")));
        owned = false;
        await NodeFSP.rm(dir, { recursive: true, force: true });
        return this;
      },
      discard: async () => {
        if (!owned) return;
        owned = false;
        try {
          await NodeFSP.rm(dir, { recursive: true, force: true });
          await this.pruneEmpty();
        } finally {
          await this.release();
        }
      },
    };
  }

  /** Copies the current install into the journal and records the handoff. */
  async start(
    id: string,
    offerId: string,
    fromVersion: string,
    toVersion: string,
    nowMs: number = Date.now(),
  ): Promise<Attempt> {
    const backupPath = this.journal.backupPath(id);
    const dir = NodePath.dirname(backupPath);
    // Copy into a staging folder and move it into place only once complete: the startup sweep
    // reclaims a copy a crash interrupted, while a recorded backup survives acknowledgment.
    const preparing = NodePath.join(this.journal.path, `staging-backup-${id}`);
    await NodeFSP.mkdir(preparing, { mode: 0o700 });
    const prepared = NodePath.join(preparing, backupName(this.journal.package));
    const attempt: Attempt = {
      id,
      offer_id: offerId,
      from_version: fromVersion,
      to_version: toVersion,
      install_path: this.journal.installPath,
      backup_path: backupPath,
      phase: "handoff",
      message: null,
      started_ms: nowMs,
      updated_ms: nowMs,
      pid: process.pid,
    };
    try {
      if (this.journal.package === "appimage") {
        try {
          await NodeFSP.link(attempt.install_path, prepared);
        } catch {
          await NodeFSP.copyFile(attempt.install_path, prepared, NodeFS.constants.COPYFILE_EXCL);
          await NodeFSP.chmod(prepared, 0o700);
          await syncFile(prepared);
        }
      } else {
        await cloneBundle(attempt.install_path, prepared, this.journal.platform);
      }
      await syncDir(preparing);
      await NodeFSP.rename(preparing, dir);
      await syncDir(this.journal.path);
      await syncDir(NodePath.dirname(this.journal.path));
      await this.write(attempt);
    } catch (error) {
      // A full bundle copy is large. Drop it unless the record naming it was persisted.
      const recorded = await this.read().catch(() => null);
      if (recorded?.id !== id) {
        await this.journal.bundleWork(async () => {
          await removeIfPresent(preparing);
          await removeIfPresent(dir);
        });
      }
      throw error;
    }
    return attempt;
  }

  /** Writes `attempt.json` atomically: temp file, fsync, rename, fsync the folder. */
  async write(attempt: Attempt): Promise<void> {
    const temp = NodePath.join(
      this.journal.path,
      `.attempt-${NodeCrypto.randomBytes(6).toString("hex")}.tmp`,
    );
    const handle = await NodeFSP.open(temp, "wx", 0o600);
    try {
      await handle.writeFile(JSON.stringify(attempt));
      await handle.sync();
    } finally {
      await handle.close();
    }
    try {
      await NodeFSP.rename(temp, NodePath.join(this.journal.path, "attempt.json"));
    } catch (error) {
      await NodeFSP.rm(temp, { force: true });
      throw error;
    }
    await syncDir(this.journal.path);
  }

  async complete(attempt: Attempt, removeBackup: boolean): Promise<void> {
    if (removeBackup) {
      const dir = NodePath.dirname(attempt.backup_path);
      const stat = await NodeFSP.lstat(dir).catch((error: unknown) => {
        if (isErrno(error, "ENOENT")) return null;
        throw error;
      });
      if (stat !== null) {
        if (!stat.isDirectory()) {
          throw new JournalError({
            code: "EINVAL",
            message: m(msg`The update backup at ${{ path: dir }} is not a folder.`),
          });
        }
        await this.journal.bundleWork(() => NodeFSP.rm(dir, { recursive: true }));
      }
    }
    await NodeFSP.unlink(NodePath.join(this.journal.path, "attempt.json"));
    await syncDir(this.journal.path);
    await this.pruneEmpty();
  }

  /**
   * Unlinks only under the held lock and only when nothing else remains. A new installer that
   * creates its lock between unlink and rmdir keeps its nonempty folder.
   */
  async pruneEmpty(): Promise<void> {
    const path = this.journal.path;
    try {
      const entries = await NodeFSP.readdir(path);
      if (!entries.every((entry) => entry === "install.lock")) return;
      await NodeFSP.unlink(NodePath.join(path, "install.lock"));
      await NodeFSP.rmdir(path);
      await syncDir(NodePath.dirname(path));
    } catch {
      // Best effort: a leftover empty journal holds no attempt.
    }
  }
}

/** `ditto` keeps the bundle's signature, extended attributes and links. */
async function cloneBundle(from: string, to: string, platform: NodeJS.Platform): Promise<void> {
  if (platform !== "darwin") {
    await NodeFSP.cp(from, to, { recursive: true, verbatimSymlinks: true, errorOnExist: true });
    return;
  }
  await execFile("/usr/bin/ditto", [from, to]).catch((error: Error) => {
    throw new Error(m(msg`Could not copy the app bundle for backup: ${{ detail: error.message }}`));
  });
}
