// oxlint-disable effecttsgo/node-builtin-import -- Releases need lstat, no-follow opens, hard-link admission, fsync and atomic renames at the adapter boundary.
/**
 * `<base>/managed/<tool>/{releases/<version>-<uuid>/, active.json, install.lock}`, ported from
 * Noli's `provider_cli_updates.rs` and `retention.rs`. `active.json` is trusted only while each
 * release it names holds an equal `provenance.json`; it also keeps the previous release for one
 * rollback, the fork's rule (Noli keeps none for provider CLIs).
 */
import * as NodeCrypto from "node:crypto";
import * as NodeFS from "node:fs";
import * as NodeFSP from "node:fs/promises";
import * as NodePath from "node:path";

import type { ManagedToolInstallPhase } from "@noli/contracts";
import { syncDir } from "@noli/shared/fsync";
import * as HostProcess from "@noli/shared/HostProcess";
import {
  extractUpdateArchive,
  extractUpdateZip,
  isUpdateArchiveError,
  STRICT_ARCHIVE_LIMITS,
} from "@noli/shared/updateArchive";
import type { UpdateFeed } from "@noli/shared/updateFeed";
import * as Context from "effect/Context";
import * as Effect from "effect/Effect";
import * as FileSystem from "effect/FileSystem";
import * as Layer from "effect/Layer";
import * as Option from "effect/Option";
import * as ChildProcessSpawner from "effect/process/ChildProcessSpawner";
import * as Schedule from "effect/Schedule";
import * as Schema from "effect/Schema";
import type * as Scope from "effect/Scope";

import * as ServerConfig from "../config.ts";
import { isProcessAlive } from "../serverRuntimeState.ts";
import {
  downloadManagedTool,
  formatDigest,
  type ManagedToolDigest,
  type ManagedToolFetchError,
  type ManagedToolRedirects,
} from "./managedToolFetch.ts";
import { type ManagedToolProbeError, probeVersion } from "./managedToolProbe.ts";

const RECORD_BYTES = 1024 * 1024;
const VERIFIED_LIMIT = 128;
const TOOL_NAME = /^[a-z][a-z0-9-]{0,31}$/;
const STABLE_VERSION = /^\d{1,9}(?:\.\d{1,9}){0,3}$/;
const UUID_V4 = /^[0-9a-f]{8}-[0-9a-f]{4}-4[0-9a-f]{3}-[89ab][0-9a-f]{3}-[0-9a-f]{12}$/;
const SHA256_HEX = /^[0-9a-f]{64}$/;

/** `provenance.json` of one release, and each half of `active.json`. */
export const ManagedToolProvenance = Schema.Struct({
  tool: Schema.String,
  version: Schema.String,
  /** `<version>-<uuid v4>`: the folder under `releases/`. */
  release: Schema.String,
  /** The publisher, for example `npm` or `github`. */
  source: Schema.String,
  url: Schema.String,
  /** Subresource-integrity form of the downloaded payload's digest. */
  digest: Schema.String,
  offerId: Schema.String,
  /** Relative to the release's `files/` folder. */
  executable: Schema.String,
  /** SHA-256 of the executable as installed. */
  sha256: Schema.String,
  bunSha256: Schema.optionalKey(Schema.String),
  scriptSha256: Schema.optionalKey(Schema.String),
});
export type ManagedToolProvenance = typeof ManagedToolProvenance.Type;

const ActiveRecord = Schema.Struct({
  active: ManagedToolProvenance,
  previous: Schema.NullOr(ManagedToolProvenance),
});
type ActiveRecord = typeof ActiveRecord.Type;

const decodeProvenance = Schema.decodeUnknownOption(Schema.fromJsonString(ManagedToolProvenance));
const encodeProvenance = Schema.encodeSync(Schema.fromJsonString(ManagedToolProvenance));
const decodeRecord = Schema.decodeUnknownOption(Schema.fromJsonString(ActiveRecord));
const encodeRecord = Schema.encodeSync(Schema.fromJsonString(ActiveRecord));
const PROVENANCE_KEYS = Object.keys(ManagedToolProvenance.fields) as ReadonlyArray<
  keyof ManagedToolProvenance
>;
const decodeJsonObject = Schema.decodeUnknownOption(
  Schema.fromJsonString(Schema.Record(Schema.String, Schema.Unknown)),
);

const LockRecord = Schema.Struct({ pid: Schema.Int });
const decodeLock = Schema.decodeUnknownOption(Schema.fromJsonString(LockRecord));
const encodeLock = Schema.encodeSync(Schema.fromJsonString(LockRecord));

export class ManagedToolBusyError extends Schema.TaggedError<ManagedToolBusyError>()(
  "ManagedToolBusyError",
  { tool: Schema.String },
) {
  override get message(): string {
    return `Another ${this.tool} install is running; retry after it finishes.`;
  }
}

/** `active.json` or a provenance it names is unsafe or does not match: fail closed. */
export class ManagedToolRecordError extends Schema.TaggedError<ManagedToolRecordError>()(
  "ManagedToolRecordError",
  {
    tool: Schema.String,
    reason: Schema.Literals(["unsafe", "invalid", "provenance_mismatch"]),
  },
) {
  override get message(): string {
    return `The ${this.tool} install record cannot be trusted (${this.reason}).`;
  }
}

/** The selected release's executable is missing or changed. Reinstalling the version repairs it. */
export class ManagedToolDamagedError extends Schema.TaggedError<ManagedToolDamagedError>()(
  "ManagedToolDamagedError",
  { tool: Schema.String, version: Schema.String },
) {
  override get message(): string {
    return `The installed ${this.tool} ${this.version} is damaged. Reinstall it to repair it.`;
  }
}

export class ManagedToolMissingError extends Schema.TaggedError<ManagedToolMissingError>()(
  "ManagedToolMissingError",
  { tool: Schema.String },
) {
  override get message(): string {
    return `${this.tool} is not installed.`;
  }
}

export class ManagedToolNoRollbackError extends Schema.TaggedError<ManagedToolNoRollbackError>()(
  "ManagedToolNoRollbackError",
  { tool: Schema.String },
) {
  override get message(): string {
    return `There is no earlier ${this.tool} release to roll back to.`;
  }
}

/** The plan names an unsafe tool, version, executable or archive folder. */
export class ManagedToolPlanError extends Schema.TaggedError<ManagedToolPlanError>()(
  "ManagedToolPlanError",
  { tool: Schema.String, field: Schema.Literals(["tool", "version", "executable"]) },
) {
  override get message(): string {
    return `The ${this.tool} install plan has an invalid ${this.field}.`;
  }
}

/** The verified payload is not an installable release. */
export class ManagedToolPackageError extends Schema.TaggedError<ManagedToolPackageError>()(
  "ManagedToolPackageError",
  {
    tool: Schema.String,
    reason: Schema.Literals([
      /** The strict extractor refused the archive; `archiveCode` names why. */
      "archive",
      /** The named executable or a required companion is missing or empty. */
      "executable",
      /** The release's manifest file does not name the expected package. */
      "manifest",
      /** The executable changed while it was probed. */
      "changed",
    ]),
    archiveCode: Schema.NullOr(Schema.String),
    cause: Schema.optional(Schema.Defect()),
  },
) {
  override get message(): string {
    return `The downloaded ${this.tool} release cannot be installed: ${this.reason}`;
  }
}

export class ManagedToolFileError extends Schema.TaggedError<ManagedToolFileError>()(
  "ManagedToolFileError",
  {
    tool: Schema.String,
    operation: Schema.Literals(["lock", "read", "stage", "publish", "prune"]),
    cause: Schema.Defect(),
  },
) {
  override get message(): string {
    return `Managed ${this.tool} files could not be updated (${this.operation}).`;
  }
}

const isRecordError = Schema.is(ManagedToolRecordError);
const isFileError = Schema.is(ManagedToolFileError);

export type ManagedToolState =
  | { readonly _tag: "Missing" }
  | {
      readonly _tag: "Ready";
      readonly active: ManagedToolProvenance;
      /** The intact rollback point, if any. */
      readonly previous: ManagedToolProvenance | null;
    }
  /** Offer a same-version repair; nothing may run this release. */
  | {
      readonly _tag: "Damaged";
      readonly active: ManagedToolProvenance;
      readonly previous: ManagedToolProvenance | null;
    };

export interface ManagedToolInstallPlan {
  readonly tool: string;
  readonly version: string;
  readonly offerId: string;
  readonly source: string;
  readonly feed: UpdateFeed;
  readonly url: string;
  readonly redirects: ManagedToolRedirects;
  readonly digest: ManagedToolDigest;
  readonly maxBytes: number;
  /** GitCafe needs a private Bun runtime, verified separately from the CLI tarball. */
  readonly bun?: { readonly url: string; readonly digest: ManagedToolDigest };
  /**
   * An archive whose entries sit below the single top-level folder `top` (null: at the archive
   * root), or the executable itself.
   */
  readonly payload:
    | {
        readonly _tag: "Archive";
        readonly format: "tar.gz" | "zip";
        readonly top: string | null;
      }
    | { readonly _tag: "Executable" };
  /** Relative to the release's `files/` folder; below `top` for an archive. */
  readonly executable: string;
  /** Other executables the release must carry, relative to `files/`. */
  readonly companions?: ReadonlyArray<string>;
  /** A JSON file in the release whose fields must equal these, like an npm `package.json`. */
  readonly manifest?: {
    readonly path: string;
    readonly fields: Readonly<Record<string, string | number>>;
  };
  /**
   * Exact `--version` output, for example `codex-cli 0.177.3`, or a pattern for tools that also
   * print a build date or commit.
   */
  readonly versionOutput: string | RegExp;
}

export interface ManagedToolLease {
  readonly release: ManagedToolProvenance;
  readonly directory: string;
  readonly executablePath: string;
}

export interface ManagedToolSwapOptions {
  /** Runs the swap of `active.json`, for example once running sessions have drained. */
  readonly aroundSwap?: <A, E>(swap: Effect.Effect<A, E>) => Effect.Effect<A, E>;
}

export interface ManagedToolInstallOptions extends ManagedToolSwapOptions {
  /** Called as each phase starts; `activating` runs inside `aroundSwap`. */
  readonly onPhase?: (phase: ManagedToolInstallPhase) => Effect.Effect<void>;
}

export type ManagedToolStoreError =
  | ManagedToolRecordError
  | ManagedToolPlanError
  | ManagedToolFileError;

export type ManagedToolInstallError =
  | ManagedToolStoreError
  | ManagedToolBusyError
  | ManagedToolPackageError
  | ManagedToolFetchError
  | ManagedToolProbeError;

export class ManagedToolStore extends Context.Service<
  ManagedToolStore,
  {
    /** Read-only: never creates, repairs or removes anything. */
    readonly inspect: (tool: string) => Effect.Effect<ManagedToolState, ManagedToolStoreError>;
    /** Interruption before the final swap keeps the active release and removes the staging. */
    readonly install: (
      plan: ManagedToolInstallPlan,
      options?: ManagedToolInstallOptions,
    ) => Effect.Effect<ManagedToolProvenance, ManagedToolInstallError>;
    /** Swaps `active` and `previous` in `active.json`. */
    readonly rollback: (
      tool: string,
      options?: ManagedToolSwapOptions,
    ) => Effect.Effect<
      ManagedToolProvenance,
      | ManagedToolStoreError
      | ManagedToolBusyError
      | ManagedToolNoRollbackError
      | ManagedToolDamagedError
    >;
    /** The intact active release, kept on disk until the scope closes. */
    readonly lease: (
      tool: string,
    ) => Effect.Effect<
      ManagedToolLease,
      ManagedToolStoreError | ManagedToolMissingError | ManagedToolDamagedError,
      Scope.Scope
    >;
    /**
     * `<base>/managed/<tool>/current`, which always names the active release's `files/`: a path
     * that stays valid across updates for callers that hold a string. Pins nothing; `lease` does.
     */
    readonly currentDirectory: (tool: string) => string;
    /** Points `current` at the active release again, as after a crash between the two writes. */
    readonly syncCurrent: (tool: string) => Effect.Effect<void, ManagedToolStoreError>;
  }
>()("noli/managedTools/ManagedToolStore") {}

const isErrno = (error: unknown, code: string) =>
  typeof error === "object" && error !== null && "code" in error && error.code === code;

/** The codes Windows answers while another process holds a file; they can also mean a refusal. */
const isFileLock = (error: unknown) =>
  ["EBUSY", "EPERM", "EACCES"].some((code) => isErrno(error, code));

const lstatOrNull = (path: string) =>
  NodeFSP.lstat(path).catch((error: unknown) => {
    if (isErrno(error, "ENOENT")) return null;
    throw error;
  });

/** Noli's `safe_relative`: plain `/`-separated names only. */
function safeRelative(text: string): boolean {
  return (
    text.length > 0 &&
    text.length <= 1024 &&
    !/[\\:\0]/.test(text) &&
    text.split("/").every((part) => part !== "" && part !== "." && part !== "..")
  );
}

function validRelease(tool: string, release: ManagedToolProvenance): boolean {
  const prefix = `${release.version}-`;
  return (
    release.tool === tool &&
    STABLE_VERSION.test(release.version) &&
    release.release.startsWith(prefix) &&
    UUID_V4.test(release.release.slice(prefix.length)) &&
    safeRelative(release.executable) &&
    (tool !== "cafe" ||
      (SHA256_HEX.test(release.bunSha256 ?? "") && SHA256_HEX.test(release.scriptSha256 ?? ""))) &&
    SHA256_HEX.test(release.sha256)
  );
}

const sameProvenance = (a: ManagedToolProvenance, b: ManagedToolProvenance) =>
  PROVENANCE_KEYS.every((key) => a[key] === b[key]);

/** Reads a small regular file without following a link at its final name. */
async function readSmallFile(path: string): Promise<string | null> {
  let handle: NodeFSP.FileHandle;
  try {
    handle = await NodeFSP.open(
      path,
      NodeFS.constants.O_RDONLY | (NodeFS.constants.O_NOFOLLOW ?? 0),
    );
  } catch {
    return null;
  }
  try {
    const stat = await handle.stat();
    if (!stat.isFile() || stat.size > RECORD_BYTES) return null;
    const buffer = Buffer.alloc(RECORD_BYTES + 1);
    const { bytesRead } = await handle.read(buffer, 0, buffer.length, 0);
    return bytesRead > RECORD_BYTES ? null : buffer.subarray(0, bytesRead).toString("utf8");
  } finally {
    await handle.close();
  }
}

async function isRealDirectory(path: string): Promise<boolean> {
  const stat = await lstatOrNull(path);
  return stat !== null && stat.isDirectory();
}

async function hashFile(path: string): Promise<string> {
  const handle = await NodeFSP.open(
    path,
    NodeFS.constants.O_RDONLY | (NodeFS.constants.O_NOFOLLOW ?? 0),
  );
  try {
    const hash = NodeCrypto.createHash("sha256");
    let size = 0;
    for await (const chunk of handle.createReadStream({
      autoClose: false,
    }) as AsyncIterable<Buffer>) {
      size += chunk.byteLength;
      if (size > STRICT_ARCHIVE_LIMITS.fileBytes) throw new Error("executable over the file limit");
      hash.update(chunk);
    }
    return hash.digest("hex");
  } finally {
    await handle.close();
  }
}

interface Stamp {
  readonly dev: number;
  readonly ino: number;
  readonly size: number;
  readonly mtimeMs: number;
  readonly ctimeMs: number;
  readonly mode: number;
}

const stampOf = (stat: NodeFS.Stats): Stamp => ({
  dev: stat.dev,
  ino: stat.ino,
  size: stat.size,
  mtimeMs: stat.mtimeMs,
  ctimeMs: stat.ctimeMs,
  mode: stat.mode,
});

const sameStamp = (a: Stamp, b: Stamp) =>
  a.dev === b.dev &&
  a.ino === b.ino &&
  a.size === b.size &&
  a.mtimeMs === b.mtimeMs &&
  a.ctimeMs === b.ctimeMs &&
  a.mode === b.mode;

const managedToolsDirectory = (baseDir: string) => NodePath.join(baseDir, "managed");

/** `<base>/managed/<tool>/current`, which follows the active release; usable without the store. */
export const currentToolDirectory = (baseDir: string, tool: string) =>
  NodePath.join(managedToolsDirectory(baseDir), tool, "current");

const make = Effect.gen(function* () {
  const config = yield* ServerConfig.ServerConfig;
  const fileSystem = yield* FileSystem.FileSystem;
  const spawner = yield* ChildProcessSpawner.ChildProcessSpawner;
  const platform = yield* HostProcess.Platform;
  const managedDir = managedToolsDirectory(config.baseDir);
  const leases = new Map<string, number>();
  // Executable path -> the stamp it had when its bytes last matched; bounded, oldest out first.
  const verified = new Map<string, { readonly sha256: string; readonly stamp: Stamp }>();

  const toolRoot = (tool: string) => NodePath.join(managedDir, tool);
  const releaseDir = (tool: string, release: string) =>
    NodePath.join(toolRoot(tool), "releases", release);
  const executablePath = (tool: string, release: ManagedToolProvenance) =>
    NodePath.join(releaseDir(tool, release.release), "files", ...release.executable.split("/"));

  const attempt = <A>(
    tool: string,
    operation: ManagedToolFileError["operation"],
    run: () => Promise<A>,
  ) =>
    Effect.tryPromise({
      try: run,
      catch: (cause) =>
        isRecordError(cause) ? cause : new ManagedToolFileError({ tool, operation, cause }),
    });

  /** Publishing moves files a virus scanner may still hold on Windows, so there it tries again. */
  const publish = (tool: string, run: () => Promise<void>) =>
    attempt(tool, "publish", run).pipe(
      Effect.retry({
        schedule: Schedule.spaced("100 millis"),
        times: 20,
        while: (error) => platform === "win32" && isFileError(error) && isFileLock(error.cause),
      }),
    );

  const checkTool = (tool: string) =>
    TOOL_NAME.test(tool)
      ? Effect.void
      : Effect.fail(new ManagedToolPlanError({ tool, field: "tool" }));

  /** Matches the release folder's provenance, refusing links anywhere below the tool root. */
  async function provenanceMatches(
    tool: string,
    release: ManagedToolProvenance,
  ): Promise<"ok" | ManagedToolRecordError["reason"]> {
    const directory = releaseDir(tool, release.release);
    if (!(await isRealDirectory(NodePath.dirname(directory)))) return "unsafe";
    const stat = await lstatOrNull(directory);
    if (stat === null) return "provenance_mismatch";
    if (!stat.isDirectory()) return "unsafe";
    const text = await readSmallFile(NodePath.join(directory, "provenance.json"));
    const recorded = text === null ? Option.none() : decodeProvenance(text);
    return Option.isSome(recorded) && sameProvenance(recorded.value, release)
      ? "ok"
      : "provenance_mismatch";
  }

  async function readRecord(tool: string): Promise<ActiveRecord | null> {
    const root = toolRoot(tool);
    const rootStat = await lstatOrNull(root);
    if (rootStat === null) return null;
    if (!rootStat.isDirectory() || !(await isRealDirectory(managedDir))) {
      throw new ManagedToolRecordError({ tool, reason: "unsafe" });
    }
    const recordPath = NodePath.join(root, "active.json");
    const stat = await lstatOrNull(recordPath);
    if (stat === null) return null;
    if (!stat.isFile()) throw new ManagedToolRecordError({ tool, reason: "unsafe" });
    const text = await readSmallFile(recordPath);
    const record = text === null ? Option.none() : decodeRecord(text);
    if (Option.isNone(record) || !validRelease(tool, record.value.active)) {
      throw new ManagedToolRecordError({ tool, reason: "invalid" });
    }
    const active = await provenanceMatches(tool, record.value.active);
    if (active !== "ok") throw new ManagedToolRecordError({ tool, reason: active });
    // A previous release that no longer matches only loses its rollback; the active one stands.
    const previous = record.value.previous;
    const keepPrevious =
      previous !== null &&
      validRelease(tool, previous) &&
      previous.release !== record.value.active.release &&
      (await provenanceMatches(tool, previous)) === "ok";
    return { active: record.value.active, previous: keepPrevious ? previous : null };
  }

  /** Noli's `VerifiedExecutable`: rehashes only when the file's stamp changed. */
  async function intact(tool: string, release: ManagedToolProvenance): Promise<boolean> {
    if (
      tool === "cafe" &&
      (!(await intactFile(tool, release, "runtime/package/bin/bun", release.bunSha256!)) ||
        !(await intactFile(tool, release, "package/cafe.js", release.scriptSha256!, false)))
    )
      return false;
    return intactFile(tool, release, release.executable, release.sha256);
  }
  async function intactFile(
    tool: string,
    release: ManagedToolProvenance,
    relative: string,
    expected: string,
    executable = true,
  ) {
    const directory = releaseDir(tool, release.release);
    const parts = ["files", ...relative.split("/")];
    let current = directory;
    for (const part of parts.slice(0, -1)) {
      current = NodePath.join(current, part);
      if (!(await isRealDirectory(current))) return false;
    }
    const path = NodePath.join(directory, ...parts);
    const before = await lstatOrNull(path);
    if (before === null || !before.isFile() || before.size === 0) return false;
    if (executable && platform !== "win32" && (before.mode & 0o100) === 0) return false;
    const stamp = stampOf(before);
    const known = verified.get(path);
    if (known !== undefined && known.sha256 === expected && sameStamp(known.stamp, stamp)) {
      verified.delete(path);
      verified.set(path, known);
      return true;
    }
    const digest = await hashFile(path).catch(() => null);
    const after = await lstatOrNull(path);
    if (digest !== expected || after === null || !sameStamp(stamp, stampOf(after))) {
      return false;
    }
    verified.delete(path);
    if (verified.size >= VERIFIED_LIMIT) verified.delete(verified.keys().next().value!);
    verified.set(path, { sha256: expected, stamp });
    return true;
  }

  async function stateOf(tool: string): Promise<ManagedToolState> {
    const record = await readRecord(tool);
    if (record === null) return { _tag: "Missing" };
    const previous =
      record.previous !== null && (await intact(tool, record.previous)) ? record.previous : null;
    return (await intact(tool, record.active))
      ? { _tag: "Ready", active: record.active, previous }
      : { _tag: "Damaged", active: record.active, previous };
  }

  async function writeRecord(tool: string, record: ActiveRecord): Promise<void> {
    const root = toolRoot(tool);
    const temp = NodePath.join(root, `.active-${NodeCrypto.randomUUID()}.json`);
    const handle = await NodeFSP.open(temp, "wx", 0o600);
    try {
      await handle.writeFile(encodeRecord(record));
      await handle.sync();
    } finally {
      await handle.close();
    }
    try {
      await NodeFSP.rename(temp, NodePath.join(root, "active.json"));
    } catch (error) {
      await NodeFSP.rm(temp, { force: true });
      throw error;
    }
    await syncDir(root);
    await linkCurrent(tool, record.active.release);
  }

  /**
   * Replaces the `current` link; it is the store's own pointer, never a trust input. A rename does
   * it in one step except on Windows, where the link is a junction (no privilege needed, absolute
   * target) that a rename cannot replace; `syncCurrent` repairs a crash between the two steps.
   */
  async function linkCurrent(tool: string, release: string | null): Promise<void> {
    const root = toolRoot(tool);
    const target = NodePath.join(root, "current");
    if (release === null) {
      await NodeFSP.rm(target, { force: true });
      return;
    }
    const temp = NodePath.join(root, `.current-${NodeCrypto.randomUUID()}`);
    const windows = platform === "win32";
    await NodeFSP.symlink(
      windows
        ? NodePath.join(releaseDir(tool, release), "files")
        : NodePath.join("releases", release, "files"),
      temp,
      "junction",
    );
    try {
      if (windows) await NodeFSP.rm(target, { force: true });
      await NodeFSP.rename(temp, target);
    } catch (error) {
      await NodeFSP.rm(temp, { force: true });
      throw error;
    }
  }

  async function prepareRoot(tool: string): Promise<void> {
    for (const directory of [
      managedDir,
      toolRoot(tool),
      NodePath.join(toolRoot(tool), "releases"),
    ]) {
      const stat = await lstatOrNull(directory);
      if (stat === null) await NodeFSP.mkdir(directory, { mode: 0o700 });
      else if (!stat.isDirectory()) throw new ManagedToolRecordError({ tool, reason: "unsafe" });
    }
  }

  /**
   * Admission by hard-linking a complete record into place, so no reader sees a half-written
   * lock. A lock whose process is gone was left by a crash and is replaced once. False when
   * another installer holds it.
   */
  async function takeLock(tool: string): Promise<boolean> {
    const root = toolRoot(tool);
    const path = NodePath.join(root, "install.lock");
    const temp = NodePath.join(root, `.lock-${NodeCrypto.randomUUID()}`);
    await NodeFSP.writeFile(temp, `${encodeLock({ pid: process.pid })}\n`, {
      flag: "wx",
      mode: 0o600,
    });
    try {
      for (let tries = 0; tries < 2; tries++) {
        try {
          await NodeFSP.link(temp, path);
          return true;
        } catch (error) {
          if (!isErrno(error, "EEXIST")) throw error;
        }
        const text = await readSmallFile(path);
        const holder = text === null ? Option.none() : decodeLock(text.trim());
        if (Option.isNone(holder) || isProcessAlive(holder.value.pid) || tries > 0) return false;
        await NodeFSP.rm(path, { force: true });
      }
      return false;
    } finally {
      await NodeFSP.rm(temp, { force: true });
    }
  }

  async function releaseLock(tool: string): Promise<void> {
    const path = NodePath.join(toolRoot(tool), "install.lock");
    const text = await readSmallFile(path);
    const holder = text === null ? Option.none() : decodeLock(text.trim());
    if (Option.isSome(holder) && holder.value.pid === process.pid) {
      await NodeFSP.rm(path, { force: true });
    }
  }

  /** Under the install lock: removes abandoned staging and every unkept, unleased release. */
  async function sweep(tool: string, keep: ReadonlyArray<string>): Promise<void> {
    const root = toolRoot(tool);
    const remove = (path: string, recursive: boolean) =>
      NodeFSP.rm(path, { recursive, force: true }).catch((error: unknown) => {
        // Windows keeps a file that still runs, as in a terminal; a later sweep takes it.
        if (platform !== "win32" || !isFileLock(error)) throw error;
      });
    for (const entry of await NodeFSP.readdir(root, { withFileTypes: true })) {
      if (
        entry.name.startsWith(".preparing-") ||
        entry.name.startsWith(".active-") ||
        entry.name.startsWith(".lock-") ||
        entry.name.startsWith(".current-")
      ) {
        await remove(NodePath.join(root, entry.name), entry.isDirectory());
      }
    }
    const releases = NodePath.join(root, "releases");
    for (const entry of await NodeFSP.readdir(releases, { withFileTypes: true })) {
      if (keep.includes(entry.name) || (leases.get(`${tool}/${entry.name}`) ?? 0) > 0) continue;
      await remove(NodePath.join(releases, entry.name), entry.isDirectory());
    }
  }

  const withInstallLock = <A, E, R>(tool: string, effect: Effect.Effect<A, E, R>) =>
    Effect.acquireUseRelease(
      attempt(tool, "lock", async () => {
        await prepareRoot(tool);
        return takeLock(tool);
      }).pipe(
        Effect.flatMap((taken) =>
          taken ? Effect.void : Effect.fail(new ManagedToolBusyError({ tool })),
        ),
      ),
      () => effect,
      () => Effect.promise(() => releaseLock(tool).catch(() => undefined)),
    );

  const inspect: ManagedToolStore["Service"]["inspect"] = Effect.fn("ManagedToolStore.inspect")(
    function* (tool) {
      yield* checkTool(tool);
      return yield* attempt(tool, "read", () => stateOf(tool));
    },
  );

  // Untraced: it runs inside `install`'s span, under the install lock.
  const installLocked = Effect.fnUntraced(function* (
    plan: ManagedToolInstallPlan,
    options: ManagedToolInstallOptions,
  ) {
    const phase = options.onPhase ?? (() => Effect.void);
    const tool = plan.tool;
    const state = yield* attempt(tool, "read", () => stateOf(tool));
    const previous =
      state._tag === "Ready" ? state.active : state._tag === "Damaged" ? state.previous : null;
    const kept =
      state._tag === "Missing"
        ? []
        : [state.active.release, ...(state.previous === null ? [] : [state.previous.release])];
    yield* attempt(tool, "prune", () => sweep(tool, kept));

    const staging = yield* Effect.acquireRelease(
      attempt(tool, "stage", () => NodeFSP.mkdtemp(NodePath.join(toolRoot(tool), ".preparing-"))),
      (directory) =>
        Effect.promise(() =>
          NodeFSP.rm(directory, { recursive: true, force: true }).catch(() => undefined),
        ),
    );
    const files = NodePath.join(staging, "files");
    const payload = NodePath.join(staging, "payload");
    const executable = NodePath.join(files, ...plan.executable.split("/"));
    yield* attempt(tool, "stage", () => NodeFSP.mkdir(files, { mode: 0o700 }));

    yield* phase("downloading");
    yield* downloadManagedTool({
      feed: plan.feed,
      url: plan.url,
      redirects: plan.redirects,
      digest: plan.digest,
      maxBytes: plan.maxBytes,
      destination: payload,
    });

    const runtime = NodePath.join(staging, "runtime.tar.gz");
    if (plan.bun)
      yield* downloadManagedTool({
        feed: plan.feed,
        url: plan.bun.url,
        redirects: "none",
        digest: plan.bun.digest,
        maxBytes: plan.maxBytes,
        destination: runtime,
      });
    yield* phase("installing");
    if (plan.payload._tag === "Archive") {
      const { format, top } = plan.payload;
      const acceptTop = top === null ? null : (name: string) => name === top;
      yield* Effect.tryPromise({
        try: () =>
          format === "zip"
            ? extractUpdateZip(payload, files, acceptTop, STRICT_ARCHIVE_LIMITS)
            : extractUpdateArchive(
                payload,
                files,
                acceptTop,
                tool === "origin"
                  ? { ...STRICT_ARCHIVE_LIMITS, omitHardLink: { name: "co", target: "origin" } }
                  : STRICT_ARCHIVE_LIMITS,
              ),
        catch: (cause) =>
          new ManagedToolPackageError({
            tool,
            reason: "archive",
            archiveCode: isUpdateArchiveError(cause) ? cause.code : null,
            cause,
          }),
      });
      yield* attempt(tool, "stage", () => NodeFSP.rm(payload));
    } else {
      yield* attempt(tool, "stage", async () => {
        await NodeFSP.mkdir(NodePath.dirname(executable), { recursive: true, mode: 0o700 });
        await NodeFSP.rename(payload, executable);
      });
    }

    const runtimeHashes = plan.bun
      ? yield* attempt(tool, "stage", async () => {
          const directory = NodePath.join(files, "runtime");
          await NodeFSP.mkdir(directory, { mode: 0o700 });
          await extractUpdateArchive(
            runtime,
            directory,
            (name) => name === "package",
            STRICT_ARCHIVE_LIMITS,
          );
          await NodeFSP.rm(runtime);
          const bun = NodePath.join(directory, "package", "bin", "bun");
          await NodeFSP.chmod(bun, 0o700);
          const script = NodePath.join(files, "package", "cafe.js");
          await NodeFSP.writeFile(
            executable,
            '#!/bin/sh\nbase="${0%/*}"\nexec "$base/../runtime/package/bin/bun" "$base/cafe.js" "$@"\n',
            { flag: "wx", mode: 0o700 },
          );
          return { bunSha256: await hashFile(bun), scriptSha256: await hashFile(script) };
        })
      : {};
    const sha256 = yield* attempt(tool, "stage", async () => {
      const stat = await lstatOrNull(executable);
      if (stat === null || !stat.isFile() || stat.size === 0) return null;
      await NodeFSP.chmod(executable, 0o700);
      return hashFile(executable);
    });
    if (sha256 === null) {
      return yield* new ManagedToolPackageError({ tool, reason: "executable", archiveCode: null });
    }
    const companionsPresent = yield* attempt(tool, "stage", async () => {
      for (const companion of plan.companions ?? []) {
        const stat = await lstatOrNull(NodePath.join(files, ...companion.split("/")));
        if (
          stat === null ||
          !stat.isFile() ||
          stat.size === 0 ||
          (platform !== "win32" && (stat.mode & 0o100) === 0)
        ) {
          return false;
        }
      }
      return true;
    });
    if (!companionsPresent) {
      return yield* new ManagedToolPackageError({ tool, reason: "executable", archiveCode: null });
    }
    const manifest = plan.manifest;
    if (manifest !== undefined) {
      const text = yield* attempt(tool, "stage", () =>
        readSmallFile(NodePath.join(files, ...manifest.path.split("/"))),
      );
      const parsed = text === null ? Option.none() : decodeJsonObject(text);
      if (
        Option.isNone(parsed) ||
        Object.entries(manifest.fields).some(([key, value]) => parsed.value[key] !== value)
      ) {
        return yield* new ManagedToolPackageError({ tool, reason: "manifest", archiveCode: null });
      }
    }
    const provenance: ManagedToolProvenance = {
      tool,
      version: plan.version,
      release: `${plan.version}-${NodeCrypto.randomUUID()}`,
      source: plan.source,
      url: plan.url,
      digest: formatDigest(plan.digest),
      offerId: plan.offerId,
      executable: plan.executable,
      ...runtimeHashes,
      sha256,
    };
    yield* attempt(tool, "stage", async () => {
      const handle = await NodeFSP.open(NodePath.join(staging, "provenance.json"), "wx", 0o600);
      try {
        await handle.writeFile(encodeProvenance(provenance));
        await handle.sync();
      } finally {
        await handle.close();
      }
    });

    const home = NodePath.join(staging, "smoke-home");
    yield* phase("verifying");
    yield* probeVersion({ executable, home, expected: plan.versionOutput }).pipe(
      Effect.provideService(FileSystem.FileSystem, fileSystem),
      Effect.provideService(ChildProcessSpawner.ChildProcessSpawner, spawner),
    );
    // Correct output cannot vouch for an executable that rewrote itself while it ran.
    const unchanged = yield* attempt(tool, "stage", async () => {
      const stat = await lstatOrNull(executable);
      return (
        stat !== null &&
        stat.isFile() &&
        (platform === "win32" || (stat.mode & 0o100) !== 0) &&
        (await hashFile(executable)) === sha256 &&
        (!plan.bun ||
          ((await hashFile(NodePath.join(files, "package", "cafe.js"))) ===
            provenance.scriptSha256 &&
            (await hashFile(NodePath.join(files, "runtime", "package", "bin", "bun"))) ===
              provenance.bunSha256))
      );
    });
    if (!unchanged) {
      return yield* new ManagedToolPackageError({ tool, reason: "changed", archiveCode: null });
    }
    yield* attempt(tool, "stage", () => NodeFSP.rm(home, { recursive: true, force: true }));

    // Rename and selection run without interruption between them; a crash between them leaves
    // an unselected release that the next install sweeps. Waiting in `aroundSwap` stays
    // interruptible, and the staging is removed then.
    const swap = phase("activating").pipe(
      Effect.andThen(
        publish(tool, () =>
          NodeFSP.rename(staging, NodePath.join(toolRoot(tool), "releases", provenance.release)),
        ).pipe(
          Effect.andThen(
            publish(tool, async () => {
              await syncDir(NodePath.join(toolRoot(tool), "releases"));
              await writeRecord(tool, { active: provenance, previous });
            }),
          ),
          Effect.uninterruptible,
        ),
      ),
    );
    yield* options.aroundSwap === undefined ? swap : options.aroundSwap(swap);

    yield* attempt(tool, "prune", () =>
      sweep(tool, [provenance.release, ...(previous === null ? [] : [previous.release])]),
    ).pipe(Effect.ignore({ log: true }));
    return provenance;
  });

  const install: ManagedToolStore["Service"]["install"] = Effect.fn("ManagedToolStore.install")(
    function* (plan, options = {}) {
      yield* Effect.annotateCurrentSpan({ tool: plan.tool, version: plan.version });
      yield* checkTool(plan.tool);
      if (!STABLE_VERSION.test(plan.version)) {
        return yield* new ManagedToolPlanError({ tool: plan.tool, field: "version" });
      }
      const top = plan.payload._tag === "Archive" ? plan.payload.top : null;
      const paths = [
        plan.executable,
        ...(plan.companions ?? []),
        ...(plan.manifest === undefined ? [] : [plan.manifest.path]),
      ];
      if (!paths.every(safeRelative) || (top !== null && plan.executable.split("/")[0] !== top)) {
        return yield* new ManagedToolPlanError({ tool: plan.tool, field: "executable" });
      }
      return yield* withInstallLock(plan.tool, Effect.scoped(installLocked(plan, options)));
    },
  );

  const rollback: ManagedToolStore["Service"]["rollback"] = Effect.fn("ManagedToolStore.rollback")(
    function* (tool, options = {}) {
      yield* checkTool(tool);
      return yield* withInstallLock(
        tool,
        Effect.gen(function* () {
          const record = yield* attempt(tool, "read", () => readRecord(tool));
          if (record === null || record.previous === null) {
            return yield* new ManagedToolNoRollbackError({ tool });
          }
          const target = record.previous;
          if (!(yield* attempt(tool, "read", () => intact(tool, target)))) {
            return yield* new ManagedToolDamagedError({ tool, version: target.version });
          }
          const swap = publish(tool, () =>
            writeRecord(tool, { active: target, previous: record.active }),
          );
          yield* options.aroundSwap === undefined ? swap : options.aroundSwap(swap);
          return target;
        }),
      );
    },
  );

  const lease: ManagedToolStore["Service"]["lease"] = Effect.fn("ManagedToolStore.lease")(
    function* (tool) {
      const state = yield* inspect(tool);
      if (state._tag === "Missing") return yield* new ManagedToolMissingError({ tool });
      if (state._tag === "Damaged") {
        return yield* new ManagedToolDamagedError({ tool, version: state.active.version });
      }
      const key = `${tool}/${state.active.release}`;
      yield* Effect.acquireRelease(
        Effect.sync(() => leases.set(key, (leases.get(key) ?? 0) + 1)),
        () =>
          Effect.sync(() => {
            const left = (leases.get(key) ?? 1) - 1;
            if (left === 0) leases.delete(key);
            else leases.set(key, left);
          }),
      );
      return {
        release: state.active,
        directory: releaseDir(tool, state.active.release),
        executablePath: executablePath(tool, state.active),
      };
    },
  );

  const syncCurrent: ManagedToolStore["Service"]["syncCurrent"] = Effect.fn(
    "ManagedToolStore.syncCurrent",
  )(function* (tool) {
    yield* checkTool(tool);
    if (!(yield* attempt(tool, "read", () => isRealDirectory(toolRoot(tool))))) return;
    const record = yield* attempt(tool, "read", () => readRecord(tool));
    yield* publish(tool, () => linkCurrent(tool, record?.active.release ?? null));
  });

  return ManagedToolStore.of({
    inspect,
    install,
    rollback,
    lease,
    currentDirectory: (tool) => currentToolDirectory(config.baseDir, tool),
    syncCurrent,
  });
});

export const layer = Layer.effect(ManagedToolStore, make);
