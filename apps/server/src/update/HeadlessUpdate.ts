// oxlint-disable effecttsgo/node-builtin-import -- The payload streams from node:http into a file handle while it is verified.
/**
 * `noli update` for a headless install (port plan, section 8.4). A failure after the `current`
 * swap is recorded, never rolled back by itself: the new build may already have migrated the
 * database, so going back needs the user to restore its pre-migration copy first.
 */
import * as NodeCrypto from "node:crypto";
import * as NodeFSP from "node:fs/promises";

import {
  type DesktopAppUpdateStatus,
  type MeshUpdateStatus,
  meshUpdateRunning,
} from "@noli/contracts";
import { writeFileStringAtomically } from "@noli/shared/atomicWrite";
import * as HostProcess from "@noli/shared/HostProcess";
import { extractUpdateArchive, isUpdateArchiveError } from "@noli/shared/updateArchive";
import * as UpdateFeed from "@noli/shared/updateFeed";
import {
  checkPackage,
  compareVersions,
  createPayloadVerifier,
  currentUpdateTarget,
  DEFAULT_FEED_BASES,
  UPDATE_REPOSITORY,
  UpdateManifestError,
  type VerifiedOffer,
} from "@noli/shared/updateManifest";
import * as Clock from "effect/Clock";
import * as Context from "effect/Context";
import * as DateTime from "effect/DateTime";
import * as Duration from "effect/Duration";
import * as Effect from "effect/Effect";
import * as FileSystem from "effect/FileSystem";
import * as Layer from "effect/Layer";
import * as Option from "effect/Option";
import * as Path from "effect/Path";
import * as Result from "effect/Result";
import * as Schema from "effect/Schema";
import * as Semaphore from "effect/Semaphore";
import { HttpClient, HttpClientResponse } from "effect/http";

import packageJson from "../../package.json" with { type: "json" };
import * as ServerConfig from "../config.ts";
import * as ProcessRunner from "../processRunner.ts";
import * as DesktopTelemetryReceiver from "../resourceTelemetry/DesktopTelemetryReceiver.ts";
import { isProcessAlive, readLiveServerRuntimeState } from "../serverRuntimeState.ts";
import * as UserService from "../service/UserService.ts";

const ATTEMPT_FILE = "update-attempt.json";
const LOCK_FILE = "update.lock";
/** Earlier one-shot launchd jobs, unloaded before the next one starts. */
const LAUNCHD_JOBS_DIR = "update-jobs";
const LAUNCHD_JOB_PREFIX = "codes.noli.update.";
/** How long an update asked for over Mesh reads as starting before its job takes the lock. */
const START_GRACE_MS = 60 * 1000;
const OFFER_TTL_MS = 30 * 60 * 1000;
const OFFER_RETRY_MS = 5 * 60 * 1000;
/** A folder name `install.sh` accepts as a version. */
const VERSION_NAME = /^[0-9A-Za-z+-][0-9A-Za-z.+-]*$/;
/** What follows `.pre-migration-v` in a finished copy; one being written adds `.partial` and more. */
const COPY_MIGRATION_ID = /^\d+$/;
const ARCHIVE_SUFFIX = ".tar.gz";
const DOWNLOAD_TIMEOUT_MS = 15 * 60 * 1000;
// A first start may migrate a large database before the server answers.
export const HEALTH_TIMEOUT = Duration.minutes(15);
const PACKAGE_PREFIX_BYTES = 64;
const RELEASES_URL = `${DEFAULT_FEED_BASES.web}/${UPDATE_REPOSITORY}/releases/latest`;

const UpdateAttemptPhase = Schema.Literals([
  "swapping",
  "restarting",
  "health_check",
  "health_failed",
  "interrupted",
]);

/** `~/.local/lib/noli/update-attempt.json`: an update that switched or is switching versions. */
const UpdateAttempt = Schema.Struct({
  schema: Schema.Literal(1),
  attemptId: Schema.String,
  from: Schema.String,
  to: Schema.String,
  phase: UpdateAttemptPhase,
  /** The `noli update` process; an unfinished phase whose process is gone was interrupted. */
  pid: Schema.Int,
  startedAt: Schema.String,
  updatedAt: Schema.String,
});
type UpdateAttempt = typeof UpdateAttempt.Type;
const decodeAttempt = Schema.decodeUnknownEffect(Schema.fromJsonString(UpdateAttempt));
const encodeAttempt = Schema.encodeEffect(Schema.fromJsonString(UpdateAttempt));

/** `~/.local/lib/noli/update.lock`: the `noli update` that runs now, from download to health check. */
const UpdateLock = Schema.Struct({ pid: Schema.Int, to: Schema.String });
type UpdateLock = typeof UpdateLock.Type;
const decodeLock = Schema.decodeUnknownOption(Schema.fromJsonString(UpdateLock));
const encodeLock = Schema.encodeSync(Schema.fromJsonString(UpdateLock));
const decodeAttemptOption = Schema.decodeUnknownOption(Schema.fromJsonString(UpdateAttempt));

const UpdateRecovery = Schema.Struct({
  platform: Schema.String,
  /** The previous version's own executable, which still runs when the new one does not. */
  previousExecutable: Schema.String,
  baseDir: Schema.String,
  databasePath: Schema.String,
  /** The copy the new build took before migrating, or null when it took none in this attempt. */
  backupPath: Schema.NullOr(Schema.String),
});
type UpdateRecovery = typeof UpdateRecovery.Type;

const shellQuote = (value: string) => `'${value.replaceAll("'", `'\\''`)}'`;

/** What went wrong with an unresolved attempt, and the steps out of it. */
function recoveryText(attempt: UpdateAttempt, recovery: UpdateRecovery): string {
  const launchd = recovery.platform === "darwin";
  const database = recovery.databasePath;
  const dropWal = `       rm -f ${shellQuote(`${database}-wal`)} ${shellQuote(`${database}-shm`)}`;
  const steps = [
    `Stop the service: ${launchd ? "launchctl bootout gui/$(id -u)/codes.noli.server" : "systemctl --user stop noli.service"}`,
    ...(recovery.backupPath === null
      ? [
          // The copy may finish, and the migration run, between this message and the stop.
          [
            `Look for a database copy that finished since, one dated after ${attempt.startedAt} whose name ends in a number:`,
            `       TZ=UTC ls -l ${shellQuote(`${database}.pre-migration-v`)}*`,
            `     If there is none, go to the next step. If there is one, restore it, and stop here if that fails:`,
            `       cp '<that copy>' ${shellQuote(database)} &&`,
            dropWal,
          ].join("\n"),
        ]
      : [
          [
            `Restore the database copy taken before Noli ${attempt.to} migrated it, and stop here if that fails:`,
            `       cp ${shellQuote(recovery.backupPath)} ${shellQuote(database)} &&`,
            dropWal,
          ].join("\n"),
        ]),
    `Switch back and restart: ${shellQuote(recovery.previousExecutable)} update --rollback --base-dir ${shellQuote(recovery.baseDir)}`,
  ];
  return [
    attempt.phase === "interrupted"
      ? `The update from Noli ${attempt.from} to ${attempt.to} was interrupted before it finished (attempt ${attempt.attemptId}).`
      : `Noli ${attempt.to} did not come up healthy after the update from ${attempt.from} (attempt ${attempt.attemptId}).`,
    `Noli did not roll back by itself, because ${attempt.to} may already have migrated your data.`,
    ...(recovery.backupPath === null
      ? [`No database copy from this update has finished yet.`]
      : []),
    "",
    `To go back to ${attempt.from}:`,
    ...steps.map((step, index) => `  ${index + 1}. ${step}`),
    `To keep ${attempt.to} and clear this attempt: noli update --resolve`,
    `Logs: ${launchd ? "~/Library/Logs/codes.noli.server.log" : "journalctl --user -u noli"}`,
  ].join("\n");
}

class HeadlessUpdateNotInstalledError extends Schema.TaggedError<HeadlessUpdateNotInstalledError>()(
  "HeadlessUpdateNotInstalledError",
  { executablePath: Schema.String },
) {
  override get message(): string {
    return `This noli runs from ${this.executablePath}, not from an install under ~/.local/lib/noli, so it cannot update itself. Get the latest release from ${RELEASES_URL}`;
  }
}

class HeadlessUpdatePackagedError extends Schema.TaggedError<HeadlessUpdatePackagedError>()(
  "HeadlessUpdatePackagedError",
  { executablePath: Schema.String },
) {
  override get message(): string {
    return `This noli runs from ${this.executablePath}, which the noli-server .deb installed, so only apt replaces it. Download the newer noli-server .deb from ${RELEASES_URL}, install it with sudo apt install ./<file>, then run noli service restart.`;
  }
}

class HeadlessUpdateNotCurrentError extends Schema.TaggedError<HeadlessUpdateNotCurrentError>()(
  "HeadlessUpdateNotCurrentError",
  { version: Schema.String, current: Schema.NullOr(Schema.String) },
) {
  override get message(): string {
    return this.current === null
      ? `~/.local/lib/noli/current is missing. Run install.sh from the Noli ${this.version} folder, then update.`
      : `This is Noli ${this.version}, but ~/.local/lib/noli/current is ${this.current}. Run ~/.local/bin/noli update instead.`;
  }
}

class HeadlessUpdateFeedError extends Schema.TaggedError<HeadlessUpdateFeedError>()(
  "HeadlessUpdateFeedError",
  {
    code: UpdateFeed.UpdateFeedErrorCode,
    status: Schema.NullOr(Schema.Number),
    retryAfterMs: Schema.NullOr(Schema.Number),
    cause: Schema.Defect(),
  },
) {
  override get message(): string {
    switch (this.code) {
      case "qualification_incomplete":
        return "NOLI_UPDATE_QUALIFICATION=1 needs NOLI_UPDATE_QUALIFICATION_API, NOLI_UPDATE_QUALIFICATION_WEB and NOLI_UPDATE_QUALIFICATION_PUBKEY.";
      case "qualification_origin":
        return "The qualification feed must use one http://127.0.0.1 origin.";
      case "unreachable":
        return "Could not reach the Noli update feed. Check the internet connection and try again.";
      case "redirect":
        return "The update feed returned a disallowed redirect.";
      case "rate_limited":
        return this.retryAfterMs === null
          ? "GitHub has rate-limited update checks. Try again later."
          : `GitHub has rate-limited update checks. Try again in ${Math.ceil(this.retryAfterMs / 60_000)} minutes.`;
      case "http_status":
        return `The update feed returned HTTP ${this.status ?? 0}.`;
      case "over_limit":
        return "The update feed exceeded the allowed download size.";
      case "interrupted":
        return "The update download was interrupted. Try again.";
    }
  }
}

const isUpdateManifestError = Schema.is(UpdateManifestError);

class HeadlessUpdateRefusedError extends Schema.TaggedError<HeadlessUpdateRefusedError>()(
  "HeadlessUpdateRefusedError",
  { code: Schema.String, cause: Schema.Defect() },
) {
  override get message(): string {
    return `The latest release did not pass Noli's checks (${this.code}).`;
  }
}

const feedFailure = (cause: unknown) =>
  UpdateFeed.isUpdateFeedError(cause)
    ? new HeadlessUpdateFeedError({
        code: cause.code,
        status: cause.status,
        retryAfterMs: cause.retryAfterMs,
        cause,
      })
    : isUpdateManifestError(cause)
      ? new HeadlessUpdateRefusedError({ code: cause.code, cause })
      : new HeadlessUpdateFeedError({
          code: "interrupted",
          status: null,
          retryAfterMs: null,
          cause,
        });

class HeadlessUpdateNoPackageError extends Schema.TaggedError<HeadlessUpdateNoPackageError>()(
  "HeadlessUpdateNoPackageError",
  { version: Schema.String, releaseUrl: Schema.String },
) {
  override get message(): string {
    return `Noli ${this.version} has no update package for this machine. Get it from ${this.releaseUrl}`;
  }
}

class HeadlessUpdateVerifyError extends Schema.TaggedError<HeadlessUpdateVerifyError>()(
  "HeadlessUpdateVerifyError",
  { code: Schema.String, cause: Schema.Defect() },
) {
  override get message(): string {
    return `The downloaded update did not pass verification (${this.code}). Nothing was changed.`;
  }
}

class HeadlessUpdateArchiveError extends Schema.TaggedError<HeadlessUpdateArchiveError>()(
  "HeadlessUpdateArchiveError",
  { code: Schema.String, entry: Schema.NullOr(Schema.String), cause: Schema.Defect() },
) {
  override get message(): string {
    return `The update archive was refused (${this.code}). Nothing was changed.`;
  }
}

class HeadlessUpdateVersionError extends Schema.TaggedError<HeadlessUpdateVersionError>()(
  "HeadlessUpdateVersionError",
  {
    expected: Schema.String,
    reported: Schema.NullOr(Schema.String),
    cause: Schema.optional(Schema.Defect()),
  },
) {
  override get message(): string {
    return this.reported === null
      ? `The downloaded Noli ${this.expected} did not run on this machine. Nothing was changed.`
      : `The downloaded Noli reports "${this.reported}", not "noli v${this.expected}". Nothing was changed.`;
  }
}

class HeadlessUpdateOccupiedError extends Schema.TaggedError<HeadlessUpdateOccupiedError>()(
  "HeadlessUpdateOccupiedError",
  { path: Schema.String },
) {
  override get message(): string {
    return `${this.path} exists and is not a Noli version folder. Move it away, then update again.`;
  }
}

class HeadlessUpdateBusyError extends Schema.TaggedError<HeadlessUpdateBusyError>()(
  "HeadlessUpdateBusyError",
  { pid: Schema.NullOr(Schema.Int) },
) {
  override get message(): string {
    return `An update is already running${this.pid === null ? "" : ` (noli update, process ${this.pid})`}. Wait for it to finish.`;
  }
}

class HeadlessUpdateUnresolvedError extends Schema.TaggedError<HeadlessUpdateUnresolvedError>()(
  "HeadlessUpdateUnresolvedError",
  { attempt: UpdateAttempt, recovery: UpdateRecovery },
) {
  override get message(): string {
    return `${recoveryText(this.attempt, this.recovery)}\nNew updates are refused until this attempt is resolved.`;
  }
}

class HeadlessUpdateHealthError extends Schema.TaggedError<HeadlessUpdateHealthError>()(
  "HeadlessUpdateHealthError",
  {
    attempt: UpdateAttempt,
    recovery: UpdateRecovery,
    /** The restart's failure; absent when the server did not report the new version in time. */
    cause: Schema.optional(Schema.Defect()),
  },
) {
  override get message(): string {
    return recoveryText(this.attempt, this.recovery);
  }
}

class HeadlessUpdateNoPreviousError extends Schema.TaggedError<HeadlessUpdateNoPreviousError>()(
  "HeadlessUpdateNoPreviousError",
  {},
) {
  override get message(): string {
    return "No previous Noli version is installed under ~/.local/lib/noli to roll back to.";
  }
}

class HeadlessUpdateServiceError extends Schema.TaggedError<HeadlessUpdateServiceError>()(
  "HeadlessUpdateServiceError",
  { version: Schema.String, cause: Schema.Defect() },
) {
  override get message(): string {
    return `Switched to Noli ${this.version}, but the service did not restart. Run: noli service install`;
  }
}

class HeadlessUpdateNotHealthyError extends Schema.TaggedError<HeadlessUpdateNotHealthyError>()(
  "HeadlessUpdateNotHealthyError",
  { version: Schema.String },
) {
  override get message(): string {
    return `Switched to Noli ${this.version} and restarted the service, but the server did not report ${this.version} in time. Check: noli service status`;
  }
}

class HeadlessUpdateFileError extends Schema.TaggedError<HeadlessUpdateFileError>()(
  "HeadlessUpdateFileError",
  { operation: Schema.String, path: Schema.String, cause: Schema.Defect() },
) {
  override get message(): string {
    return `Could not ${this.operation} ${this.path}.`;
  }
}

class HeadlessUpdateDetachError extends Schema.TaggedError<HeadlessUpdateDetachError>()(
  "HeadlessUpdateDetachError",
  {
    command: Schema.String,
    exitCode: Schema.NullOr(Schema.Number),
    cause: Schema.optional(Schema.Defect()),
  },
) {
  override get message(): string {
    return this.exitCode === null
      ? `Could not start the update with ${this.command}.`
      : `Could not start the update: ${this.command} exited with code ${this.exitCode}.`;
  }
}

type HeadlessUpdateError =
  | HeadlessUpdateNotInstalledError
  | HeadlessUpdatePackagedError
  | HeadlessUpdateNotCurrentError
  | HeadlessUpdateFeedError
  | HeadlessUpdateRefusedError
  | HeadlessUpdateNoPackageError
  | HeadlessUpdateVerifyError
  | HeadlessUpdateArchiveError
  | HeadlessUpdateVersionError
  | HeadlessUpdateOccupiedError
  | HeadlessUpdateBusyError
  | HeadlessUpdateUnresolvedError
  | HeadlessUpdateHealthError
  | HeadlessUpdateNoPreviousError
  | HeadlessUpdateServiceError
  | HeadlessUpdateNotHealthyError
  | HeadlessUpdateFileError
  | HeadlessUpdateDetachError;

interface UpdateStatus {
  readonly libDir: string;
  /** The running version, named by its folder. */
  readonly version: string;
  readonly attempt: UpdateAttempt | null;
  /** Set while `attempt` blocks new updates; its message holds the recovery steps. */
  readonly unresolved: HeadlessUpdateUnresolvedError | null;
  /** The version `--rollback` switches to, or null when none is installed. */
  readonly previous: string | null;
}

interface UpdateOffer {
  readonly version: string;
  readonly releaseUrl: string;
  /** Null when the release has no package for this machine. */
  readonly payload: VerifiedOffer | null;
}

export type UpdateStep = "download" | "unpack" | "switch" | "restart" | "health";

interface SwitchResult {
  readonly from: string;
  readonly to: string;
  /** False when no Noli service is installed to restart. */
  readonly restarted: boolean;
}

export class HeadlessUpdate extends Context.Service<
  HeadlessUpdate,
  {
    /** The install and any unresolved attempt, without the network. */
    readonly status: Effect.Effect<UpdateStatus, HeadlessUpdateError>;
    /** The newer release, or null when this is the latest. */
    readonly check: Effect.Effect<UpdateOffer | null, HeadlessUpdateError>;
    readonly install: (
      offer: UpdateOffer,
      onStep: (step: UpdateStep) => Effect.Effect<void>,
    ) => Effect.Effect<
      SwitchResult & { readonly removed: ReadonlyArray<string> },
      HeadlessUpdateError
    >;
    /** Switches `current` to the previous version, clears the attempt and restarts. */
    readonly rollback: (
      onStep: (step: UpdateStep) => Effect.Effect<void>,
    ) => Effect.Effect<SwitchResult, HeadlessUpdateError>;
    /** Clears the attempt and returns it, or null when there was none. */
    readonly resolve: Effect.Effect<UpdateAttempt | null, HeadlessUpdateError>;
    /** For a server that is up: ends the attempt that gave up waiting for it. */
    readonly settleLateStart: Effect.Effect<void>;
    /**
     * What a paired controller sees on `/api/mesh/update`. Never fails: a server that cannot
     * update itself says why.
     */
    readonly meshStatus: Effect.Effect<MeshUpdateStatus>;
    /**
     * Starts `noli update --yes` outside the service's process tree, which a restart kills, and
     * answers as soon as it runs. A running update is answered as it is, not started twice.
     * With `release`, only that version: another offer by then is answered and nothing starts.
     */
    readonly startDetached: (
      release?: string,
    ) => Effect.Effect<MeshUpdateStatus, HeadlessUpdateDetachError>;
  }
>()("noli/update/HeadlessUpdate") {}

/** Streams the payload to `file`, checking size, digest, signature and package magic. */
async function downloadPayload(input: {
  readonly feed: UpdateFeed.UpdateFeed;
  readonly payload: VerifiedOffer;
  readonly version: string;
  readonly file: string;
  readonly signal: AbortSignal;
}): Promise<void> {
  const { platform } = input.payload;
  const verifier = createPayloadVerifier(platform, input.version, input.feed.publicKey);
  const response = await UpdateFeed.feedGet(input.feed, platform.url, platform.size, input.signal);
  const prefix = Buffer.alloc(PACKAGE_PREFIX_BYTES);
  let bytes = 0;
  const handle = await NodeFSP.open(input.file, "wx", 0o600);
  try {
    for await (const chunk of response as AsyncIterable<Buffer>) {
      if (bytes < PACKAGE_PREFIX_BYTES) chunk.copy(prefix, bytes, 0, PACKAGE_PREFIX_BYTES - bytes);
      bytes += chunk.byteLength;
      verifier.update(chunk);
      await handle.write(chunk);
    }
    await handle.sync();
  } catch (error) {
    response.destroy();
    throw error;
  } finally {
    await handle.close();
  }
  verifier.finish();
  checkPackage(input.payload.target, prefix.subarray(0, Math.min(bytes, PACKAGE_PREFIX_BYTES)));
}

const EnvironmentVersion = Schema.Struct({ serverVersion: Schema.String });

const make = Effect.fn("HeadlessUpdate.make")(function* (options: {
  readonly healthTimeout: Duration.Input;
  readonly healthInterval: Duration.Input;
}) {
  const fs = yield* FileSystem.FileSystem;
  const path = yield* Path.Path;
  const runner = yield* ProcessRunner.ProcessRunner;
  const userService = yield* UserService.UserService;
  const httpClient = yield* HttpClient.HttpClient;
  const config = yield* ServerConfig.ServerConfig;
  const homeDir = yield* HostProcess.HomeDirectory;
  const executablePath = yield* HostProcess.ExecutablePath;
  const platform = yield* HostProcess.Platform;
  const arch = yield* HostProcess.Architecture;
  const environment = yield* HostProcess.Environment;
  const uid = yield* HostProcess.UserId;
  // Only a server has it; `noli update` runs without one.
  const desktopApp = yield* Effect.serviceOption(DesktopTelemetryReceiver.DesktopTelemetryReceiver);

  const libDir = path.join(homeDir, ".local", "lib", "noli");
  const currentLink = path.join(libDir, "current");
  const attemptPath = path.join(libDir, ATTEMPT_FILE);
  const lockPath = path.join(libDir, LOCK_FILE);

  const fileError = (operation: string, filePath: string) => (cause: unknown) =>
    new HeadlessUpdateFileError({ operation, path: filePath, cause });

  /** The running version, when this executable is `~/.local/lib/noli/<version>/noli`. */
  const runningVersion = Effect.gen(function* () {
    const realLib = yield* fs.realPath(libDir).pipe(Effect.option);
    const executable = yield* fs
      .realPath(executablePath)
      .pipe(Effect.orElseSucceed(() => executablePath));
    if (UserService.isPackageExecutable(executable)) {
      return yield* new HeadlessUpdatePackagedError({ executablePath: executable });
    }
    const parts = Option.isSome(realLib)
      ? path.relative(realLib.value, executable).split(path.sep)
      : [];
    const [version, name] = parts;
    if (
      parts.length !== 2 ||
      name !== "noli" ||
      version === undefined ||
      !VERSION_NAME.test(version)
    ) {
      return yield* new HeadlessUpdateNotInstalledError({ executablePath: executable });
    }
    return version;
  });

  const readCurrent = fs.readLink(currentLink).pipe(Effect.option, Effect.map(Option.getOrNull));

  /** A folder `install.sh` or this updater wrote, never an unrelated one that sits here. */
  const isInstalledVersion = Effect.fn("HeadlessUpdate.isInstalledVersion")(function* (
    name: string,
  ) {
    if (!VERSION_NAME.test(name)) return false;
    const dir = path.join(libDir, name);
    if (Option.isSome(yield* fs.readLink(dir).pipe(Effect.option))) return false;
    const info = yield* fs.stat(dir).pipe(Effect.option);
    if (Option.isNone(info) || info.value.type !== "Directory") return false;
    const has = (file: string) =>
      fs.exists(path.join(dir, file)).pipe(Effect.orElseSucceed(() => false));
    return (yield* has("noli")) && (yield* has("install.sh"));
  });

  const installedVersions = Effect.gen(function* () {
    const names = yield* fs.readDirectory(libDir).pipe(Effect.orElseSucceed(() => []));
    return yield* Effect.filter(names, isInstalledVersion);
  });

  const writeAttempt = Effect.fn("HeadlessUpdate.writeAttempt")(
    function* (attempt: UpdateAttempt) {
      const written = { ...attempt, updatedAt: DateTime.formatIso(yield* DateTime.now) };
      const contents = yield* encodeAttempt(written);
      yield* writeFileStringAtomically({ filePath: attemptPath, contents: `${contents}\n` }).pipe(
        Effect.provideService(FileSystem.FileSystem, fs),
        Effect.provideService(Path.Path, path),
      );
      return written;
    },
    Effect.mapError(fileError("write", attemptPath)),
  );

  const clearAttempt = fs
    .remove(attemptPath, { force: true })
    .pipe(Effect.mapError(fileError("remove", attemptPath)));

  /** The attempt on disk; an unfinished one whose process is gone becomes `interrupted`. */
  const readAttempt = Effect.gen(function* () {
    const text = yield* fs.readFileString(attemptPath).pipe(
      Effect.asSome,
      Effect.catchIf(
        (error) => error.reason._tag === "NotFound",
        () => Effect.succeed(Option.none<string>()),
      ),
      Effect.mapError(fileError("read", attemptPath)),
    );
    if (Option.isNone(text)) return null;
    const attempt = yield* decodeAttempt(text.value).pipe(
      Effect.mapError(fileError("read", attemptPath)),
    );
    if (attempt.phase === "health_failed" || attempt.phase === "interrupted") return attempt;
    if (attempt.pid !== process.pid && isProcessAlive(attempt.pid)) {
      return yield* new HeadlessUpdateBusyError({ pid: attempt.pid });
    }
    return yield* writeAttempt({ ...attempt, phase: "interrupted" });
  });

  /** The update lock, when the process holding it still runs. */
  const lockHolder = fs.readFileString(lockPath).pipe(
    Effect.option,
    Effect.map((text) =>
      Option.flatMap(text, decodeLock).pipe(Option.filter((lock) => isProcessAlive(lock.pid))),
    ),
  );

  const takeLock = Effect.fn("HeadlessUpdate.takeLock")(function* (to: string) {
    const contents = `${encodeLock({ pid: process.pid, to })}\n`;
    // A lock whose process is gone was left by a crash, and is replaced once.
    for (const replaced of [false, true]) {
      const created = yield* fs
        .writeFileString(lockPath, contents, { flag: "wx", mode: 0o600 })
        .pipe(
          Effect.as(true),
          Effect.catchIf(
            (error) => error.reason._tag === "AlreadyExists",
            () => Effect.succeed(false),
          ),
          Effect.mapError(fileError("lock", lockPath)),
        );
      if (created) return;
      const holder = yield* lockHolder;
      if (Option.isSome(holder) || replaced) {
        return yield* new HeadlessUpdateBusyError({
          pid: Option.match(holder, { onNone: () => null, onSome: (lock) => lock.pid }),
        });
      }
      yield* fs
        .remove(lockPath, { force: true })
        .pipe(Effect.mapError(fileError("remove", lockPath)));
    }
  });

  /** Removes the lock only while it is still this process's own. */
  const releaseLock = fs.readFileString(lockPath).pipe(
    Effect.option,
    Effect.flatMap((text) =>
      Option.exists(Option.flatMap(text, decodeLock), (lock) => lock.pid === process.pid)
        ? fs.remove(lockPath, { force: true })
        : Effect.void,
    ),
    Effect.ignore,
  );

  /** One update or rollback at a time, held from the download through the health check. */
  const withLock = <A, E, R>(to: string, effect: Effect.Effect<A, E, R>) =>
    Effect.acquireUseRelease(
      takeLock(to),
      () => effect,
      () => releaseLock,
    );

  const recoveryFor = Effect.fn("HeadlessUpdate.recoveryFor")(function* (attempt: UpdateAttempt) {
    const directory = path.dirname(config.dbPath);
    const prefix = `${path.basename(config.dbPath)}.pre-migration-v`;
    const started = Option.match(DateTime.make(attempt.startedAt), {
      onNone: () => Number.POSITIVE_INFINITY,
      onSome: DateTime.toEpochMillis,
    });
    let backupPath: string | null = null;
    for (const name of yield* fs.readDirectory(directory).pipe(Effect.orElseSucceed(() => []))) {
      if (!name.startsWith(prefix) || !COPY_MIGRATION_ID.test(name.slice(prefix.length))) continue;
      const candidate = path.join(directory, name);
      const modified = (yield* fs.stat(candidate).pipe(Effect.option)).pipe(
        Option.flatMap((info) => info.mtime),
      );
      // An older copy predates this attempt; restoring it would lose data written since.
      if (Option.isSome(modified) && modified.value.getTime() >= started) backupPath = candidate;
    }
    return {
      platform,
      previousExecutable: path.join(libDir, attempt.from, "noli"),
      baseDir: config.baseDir,
      databasePath: config.dbPath,
      backupPath,
    };
  });

  const unresolved = (attempt: UpdateAttempt) =>
    recoveryFor(attempt).pipe(
      Effect.map((recovery) => new HeadlessUpdateUnresolvedError({ attempt, recovery })),
    );

  const semverOrder = (a: string, b: string) => {
    try {
      return compareVersions(a, b);
    } catch {
      return 0;
    }
  };

  const previousVersion = Effect.fn("HeadlessUpdate.previousVersion")(function* (
    current: string | null,
    attempt: UpdateAttempt | null,
  ) {
    const installed = yield* installedVersions;
    if (attempt !== null && installed.includes(attempt.from)) return attempt.from;
    return (
      installed
        .filter((name) => current === null || semverOrder(name, current) < 0)
        .toSorted(semverOrder)
        .at(-1) ?? null
    );
  });

  /** rename(2) replaces the link in one step, so `current` never goes missing. */
  const swapCurrent = Effect.fn("HeadlessUpdate.swapCurrent")(
    function* (version: string) {
      const next = path.join(libDir, `.current.${process.pid}`);
      yield* fs.remove(next, { force: true });
      yield* fs.symlink(version, next);
      yield* fs.rename(next, currentLink);
    },
    Effect.mapError(fileError("switch", currentLink)),
  );

  const serviceInstalled = userService.status.pipe(
    Effect.map((status) => status.unit === "managed"),
    Effect.orElseSucceed(() => false),
  );

  const reportsVersion = Effect.fn("HeadlessUpdate.reportsVersion")(
    function* (version: string) {
      const running = yield* readLiveServerRuntimeState(config.serverRuntimeStatePath);
      if (Option.isNone(running)) return false;
      const descriptor = yield* httpClient
        .get(`${running.value.origin}/.well-known/noli/environment`)
        .pipe(
          Effect.flatMap(HttpClientResponse.filterStatusOk),
          Effect.flatMap(HttpClientResponse.schemaBodyJson(EnvironmentVersion)),
        );
      return descriptor.serverVersion === version;
    },
    Effect.provideService(FileSystem.FileSystem, fs),
    Effect.timeout(Duration.seconds(5)),
    Effect.orElseSucceed(() => false),
  );

  /** Polls the running server until it reports `version`, for at most the health timeout. */
  const waitForVersion = Effect.fn("HeadlessUpdate.waitForVersion")(function* (version: string) {
    const reported = yield* Effect.gen(function* () {
      while (!(yield* reportsVersion(version))) yield* Effect.sleep(options.healthInterval);
    }).pipe(Effect.timeoutOption(options.healthTimeout));
    return Option.isSome(reported);
  });

  /**
   * The unresolved attempt. One whose version is up after all is over; only a holder of the
   * update lock removes its file, which may be a newer update's by now.
   */
  const openAttempt = Effect.gen(function* () {
    const attempt = yield* readAttempt;
    return attempt !== null && (yield* reportsVersion(attempt.to)) ? null : attempt;
  });

  /** Records `health_failed` and fails with the steps out of it. */
  const healthFailed = Effect.fn("HeadlessUpdate.healthFailed")(function* (
    attempt: UpdateAttempt,
    cause?: unknown,
  ) {
    const failed = yield* writeAttempt({ ...attempt, phase: "health_failed" });
    const recovery = yield* recoveryFor(failed);
    return yield* new HeadlessUpdateHealthError({
      attempt: failed,
      recovery,
      ...(cause === undefined ? {} : { cause }),
    });
  });

  /** Keeps `keep` and removes every other version folder; a failure only leaves disk used. */
  const prune = Effect.fn("HeadlessUpdate.prune")(function* (keep: ReadonlyArray<string>) {
    const removed: Array<string> = [];
    for (const name of yield* installedVersions) {
      if (keep.includes(name)) continue;
      const gone = yield* fs.remove(path.join(libDir, name), { recursive: true }).pipe(
        Effect.as(true),
        Effect.orElseSucceed(() => false),
      );
      if (gone) removed.push(name);
    }
    return removed;
  });

  const configuredFeed = (version: string) =>
    Effect.try({
      try: () => UpdateFeed.configuredFeed(version, environment),
      catch: feedFailure,
    });

  const checkVersion = Effect.fn("HeadlessUpdate.checkVersion")(function* (
    executable: string,
    version: string,
  ) {
    const result = yield* runner
      .run({
        command: executable,
        args: ["--version"],
        env: { NO_COLOR: "1" },
        timeout: Duration.seconds(30),
      })
      .pipe(
        Effect.mapError(
          (cause) => new HeadlessUpdateVersionError({ expected: version, reported: null, cause }),
        ),
      );
    const reported = result.stdout.trim();
    if (result.code !== 0 || reported !== `noli v${version}`) {
      return yield* new HeadlessUpdateVersionError({ expected: version, reported });
    }
  });

  /** Moves the verified folder to `<version>`, replacing a folder an earlier update left. */
  const placeVersion = Effect.fn("HeadlessUpdate.placeVersion")(function* (
    unpacked: string,
    version: string,
  ) {
    const versionDir = path.join(libDir, version);
    const occupied = yield* fs
      .exists(versionDir)
      .pipe(Effect.mapError(fileError("inspect", versionDir)));
    if (!occupied) {
      return yield* fs
        .rename(unpacked, versionDir)
        .pipe(Effect.mapError(fileError("place", versionDir)));
    }
    if (!(yield* isInstalledVersion(version))) {
      return yield* new HeadlessUpdateOccupiedError({ path: versionDir });
    }
    const aside = path.join(libDir, `.replaced-${version}.${process.pid}`);
    yield* fs.rename(versionDir, aside).pipe(Effect.mapError(fileError("replace", versionDir)));
    yield* fs.rename(unpacked, versionDir).pipe(Effect.mapError(fileError("place", versionDir)));
    yield* fs.remove(aside, { recursive: true }).pipe(Effect.ignore);
  });

  const status: HeadlessUpdate["Service"]["status"] = Effect.gen(function* () {
    const version = yield* runningVersion;
    const attempt = yield* openAttempt;
    const previous = yield* previousVersion((yield* readCurrent) ?? version, attempt);
    const unresolvedError = attempt === null ? null : yield* unresolved(attempt);
    return { libDir, version, attempt, unresolved: unresolvedError, previous };
  }).pipe(Effect.withSpan("HeadlessUpdate.status"));

  const discover = Effect.fn("HeadlessUpdate.discover")(function* (version: string) {
    const feed = yield* configuredFeed(version);
    const target = currentUpdateTarget(platform, arch, "server");
    const found = yield* Effect.tryPromise({
      try: () => UpdateFeed.discoverRelease(feed, version, target),
      catch: feedFailure,
    });
    if (found === null) return null;
    return {
      version: found.release.version,
      releaseUrl: found.release.releaseUrl,
      payload: found.payload,
    };
  });

  const check: HeadlessUpdate["Service"]["check"] = runningVersion.pipe(
    Effect.flatMap(discover),
    Effect.withSpan("HeadlessUpdate.check"),
  );

  // Untraced: it runs inside `install`'s span, under the lock.
  const installLocked = Effect.fnUntraced(function* (
    from: string,
    offer: UpdateOffer,
    onStep: (step: UpdateStep) => Effect.Effect<void>,
  ) {
    // An unresolved attempt comes first: after a failed swap `current` is the new version.
    const existing = yield* openAttempt;
    if (existing !== null) {
      const blocked = yield* unresolved(existing);
      return yield* blocked;
    }
    yield* clearAttempt;
    const current = yield* readCurrent;
    if (current !== from) {
      return yield* new HeadlessUpdateNotCurrentError({ version: from, current });
    }
    const payload = offer.payload;
    if (payload === null) {
      return yield* new HeadlessUpdateNoPackageError({
        version: offer.version,
        releaseUrl: offer.releaseUrl,
      });
    }
    const to = offer.version;
    yield* Effect.annotateCurrentSpan({ from, to });
    const feed = yield* configuredFeed(from);
    const partial = path.join(libDir, `${to}.partial`);
    const archive = path.join(partial, payload.platform.name);
    const top = payload.platform.name.slice(0, -ARCHIVE_SUFFIX.length);

    yield* Effect.gen(function* () {
      yield* fs.remove(partial, { recursive: true, force: true });
      yield* fs.makeDirectory(partial, { recursive: true, mode: 0o700 });
    }).pipe(Effect.mapError(fileError("prepare", partial)));
    yield* Effect.gen(function* () {
      yield* onStep("download");
      yield* Effect.tryPromise({
        try: (signal) =>
          downloadPayload({
            feed,
            payload,
            version: to,
            file: archive,
            signal: AbortSignal.any([signal, AbortSignal.timeout(DOWNLOAD_TIMEOUT_MS)]),
          }),
        catch: (cause) =>
          isUpdateManifestError(cause)
            ? new HeadlessUpdateVerifyError({ code: cause.code, cause })
            : feedFailure(cause),
      });
      yield* onStep("unpack");
      const unpacked = yield* Effect.tryPromise({
        try: () => extractUpdateArchive(archive, partial, (name) => name === top),
        catch: (cause) =>
          isUpdateArchiveError(cause)
            ? new HeadlessUpdateArchiveError({ code: cause.code, entry: cause.path, cause })
            : new HeadlessUpdateFileError({ operation: "unpack", path: archive, cause }),
      });
      yield* checkVersion(path.join(unpacked, "noli"), to);
      yield* placeVersion(unpacked, to);
    }).pipe(
      Effect.ensuring(fs.remove(partial, { recursive: true, force: true }).pipe(Effect.ignore)),
    );

    const startedAt = DateTime.formatIso(yield* DateTime.now);
    const swapping = yield* writeAttempt({
      schema: 1,
      attemptId: NodeCrypto.randomUUID(),
      from,
      to,
      phase: "swapping",
      pid: process.pid,
      startedAt,
      updatedAt: startedAt,
    });
    yield* onStep("switch");
    yield* swapCurrent(to);
    if (!(yield* serviceInstalled)) {
      yield* clearAttempt;
      return { from, to, restarted: false, removed: yield* prune([from, to]) };
    }

    const restarting = yield* writeAttempt({ ...swapping, phase: "restarting" });
    yield* onStep("restart");
    yield* userService.restart.pipe(Effect.catch((cause) => healthFailed(restarting, cause)));
    const checking = yield* writeAttempt({ ...restarting, phase: "health_check" });
    yield* onStep("health");
    if (!(yield* waitForVersion(to))) return yield* healthFailed(checking);
    yield* clearAttempt;
    return { from, to, restarted: true, removed: yield* prune([from, to]) };
  });

  const install = Effect.fn("HeadlessUpdate.install")(function* (
    offer: UpdateOffer,
    onStep: (step: UpdateStep) => Effect.Effect<void>,
  ) {
    const from = yield* runningVersion;
    return yield* withLock(offer.version, installLocked(from, offer, onStep));
  });

  const rollback = Effect.fn("HeadlessUpdate.rollback")(function* (
    onStep: (step: UpdateStep) => Effect.Effect<void>,
  ) {
    const running = yield* runningVersion;
    const attempt = yield* readAttempt;
    const from = (yield* readCurrent) ?? running;
    const to = yield* previousVersion(from, attempt);
    if (to === null) return yield* new HeadlessUpdateNoPreviousError();
    yield* Effect.annotateCurrentSpan({ from, to });
    return yield* withLock(
      to,
      Effect.gen(function* () {
        yield* onStep("switch");
        yield* swapCurrent(to);
        yield* clearAttempt;
        if (!(yield* serviceInstalled)) return { from, to, restarted: false };
        yield* onStep("restart");
        // Install, not restart: after `launchctl bootout` the agent must be bootstrapped again.
        yield* userService.install.pipe(
          Effect.mapError((cause) => new HeadlessUpdateServiceError({ version: to, cause })),
        );
        yield* onStep("health");
        if (!(yield* waitForVersion(to))) {
          return yield* new HeadlessUpdateNotHealthyError({ version: to });
        }
        return { from, to, restarted: true };
      }),
    );
  });

  const resolve: HeadlessUpdate["Service"]["resolve"] = Effect.gen(function* () {
    const running = yield* runningVersion;
    // An unreadable attempt is still the user's to clear.
    const attempt = readAttempt.pipe(
      Effect.catchTags({ HeadlessUpdateFileError: () => Effect.succeed(null) }),
    );
    return yield* withLock(
      running,
      Effect.tap(attempt, () => clearAttempt),
    );
  }).pipe(Effect.withSpan("HeadlessUpdate.resolve"));

  let offerCache: { readonly until: number; readonly offer: UpdateOffer | null } | undefined;
  /** The update this server started; it restarts, and forgets it, once the update switches. */
  let requested: { readonly to: string; readonly at: number; locked: boolean } | undefined;
  /** The install the desktop app was asked for, and what it had said before that. */
  let desktopRequest:
    | { to: string; at: number; before: DesktopAppUpdateStatus | undefined }
    | undefined;
  const startPermit = yield* Semaphore.make(1);

  /**
   * Asking for a status costs no release check while an earlier answer is fresh. It compares
   * against this build's version, so a server that cannot update itself still names the release.
   */
  const cachedOffer = Effect.gen(function* () {
    const now = yield* Clock.currentTimeMillis;
    if (offerCache !== undefined && now < offerCache.until) return offerCache.offer;
    const found = yield* discover(packageJson.version).pipe(Effect.option);
    offerCache = {
      until: now + (Option.isSome(found) ? OFFER_TTL_MS : OFFER_RETRY_MS),
      offer: Option.getOrNull(found),
    };
    return offerCache.offer;
  });
  const offered = cachedOffer.pipe(
    Effect.map((offer) => (offer?.payload ? { offer: { version: offer.version } } : {})),
  );

  const storedAttempt = fs
    .readFileString(attemptPath)
    .pipe(Effect.option, Effect.map(Option.flatMap(decodeAttemptOption)));
  const hasEnded = ({ phase, pid }: UpdateAttempt) =>
    phase === "health_failed" || phase === "interrupted" || !isProcessAlive(pid);

  /**
   * Finishes an ended attempt for the version this server runs, as its own updater would have.
   * Left on disk, it would come back with its database copy, by then old, the next time the
   * server is down.
   */
  const settleLateStart: HeadlessUpdate["Service"]["settleLateStart"] = Effect.gen(function* () {
    const running = yield* runningVersion;
    const over = storedAttempt.pipe(
      Effect.map(Option.filter((attempt) => hasEnded(attempt) && attempt.to === running)),
    );
    if (Option.isNone(yield* over)) return;
    yield* withLock(
      running,
      Effect.gen(function* () {
        const attempt = yield* over;
        if (Option.isNone(attempt)) return;
        yield* clearAttempt;
        // `install.sh` may have switched to another version that waits for a restart.
        if ((yield* readCurrent) !== running) return;
        yield* prune([attempt.value.from, attempt.value.to]);
      }),
    );
  }).pipe(Effect.ignore, Effect.withSpan("HeadlessUpdate.settleLateStart"));

  /**
   * The running or unresolved update. An update this server started that ended before switching
   * versions reads as `failed`.
   */
  const progress = Effect.fnUntraced(function* (running: string) {
    const attempt = yield* storedAttempt;
    if (Option.isSome(attempt)) {
      const { phase, to } = attempt.value;
      const ended = hasEnded(attempt.value);
      if (!ended || to !== running) {
        requested = undefined;
        return { phase: ended && phase !== "health_failed" ? "interrupted" : phase, to };
      }
    }
    // This server holds the lock only to settle an ended attempt; an update is its own process.
    const holder = Option.filter(yield* lockHolder, (lock) => lock.pid !== process.pid);
    if (Option.isSome(holder)) {
      if (requested !== undefined) requested.locked = true;
      return { phase: "downloading", to: holder.value.to };
    }
    if (requested === undefined) return null;
    const now = yield* Clock.currentTimeMillis;
    return {
      phase: !requested.locked && now - requested.at < START_GRACE_MS ? "starting" : "failed",
      to: requested.to,
    };
  });

  /** What the desktop app said last, or the install it was asked for and has not reported yet. */
  const desktopAppUpdate = Effect.gen(function* () {
    const said = Option.isNone(desktopApp)
      ? Option.none<DesktopAppUpdateStatus>()
      : yield* desktopApp.value.appUpdate;
    if (Option.isNone(said)) return null;
    const app = said.value;
    const asked = desktopRequest;
    if (asked === undefined) return app;
    if ((app !== asked.before && app.attempt !== null) || app.offer !== asked.to) {
      desktopRequest = undefined;
      return app;
    }
    const now = yield* Clock.currentTimeMillis;
    const phase = now - asked.at < START_GRACE_MS ? "starting" : "failed";
    return { ...app, attempt: { phase, to: asked.to } };
  });

  const askDesktopApp = Effect.fnUntraced(function* (to: string) {
    if (Option.isNone(desktopApp)) return;
    const before = Option.getOrUndefined(yield* desktopApp.value.appUpdate);
    yield* desktopApp.value
      .installAppUpdate(to)
      .pipe(
        Effect.mapError(
          (cause) =>
            new HeadlessUpdateDetachError({ command: "desktop app", exitCode: null, cause }),
        ),
      );
    desktopRequest = { to, at: yield* Clock.currentTimeMillis, before };
  });

  const meshStatus: HeadlessUpdate["Service"]["meshStatus"] = Effect.gen(function* () {
    const base = { v: 1, version: packageJson.version };
    // The controller shows why only when there is a newer release, so every refusal names it.
    const cannot = (reason: string) =>
      offered.pipe(
        Effect.map((offer): MeshUpdateStatus => ({ ...base, canUpdate: false, reason, ...offer })),
      );
    // The desktop app updates the server it bundles, and says how that stands.
    if (config.mode === "desktop") {
      const app = yield* desktopAppUpdate;
      if (app === null) return yield* cannot("desktop");
      const known = {
        ...base,
        desktop: true,
        ...(app.offer === null ? {} : { offer: { version: app.offer } }),
        ...(app.attempt === null ? {} : { attempt: app.attempt }),
      };
      if (app.attempt !== null && app.attempt.phase !== "failed") {
        return meshUpdateRunning({ ...known, canUpdate: true })
          ? { ...known, canUpdate: true }
          : { ...known, canUpdate: false, reason: "unresolved" };
      }
      return app.canInstall
        ? { ...known, canUpdate: true }
        : { ...known, canUpdate: false, reason: "desktop" };
    }
    if (platform !== "linux" && platform !== "darwin") {
      return { ...base, canUpdate: false, reason: "unsupported_platform" };
    }
    const running = yield* Effect.result(runningVersion);
    if (Result.isFailure(running)) {
      return yield* cannot(
        running.failure._tag === "HeadlessUpdatePackagedError"
          ? "package_manager"
          : "not_installed",
      );
    }
    yield* settleLateStart;
    const attempt = yield* progress(running.success);
    if (attempt !== null && attempt.phase !== "failed") {
      const status: MeshUpdateStatus = { ...base, canUpdate: true, attempt };
      return meshUpdateRunning(status) ? status : { ...(yield* cannot("unresolved")), attempt };
    }
    if (!(yield* serviceInstalled)) return yield* cannot("no_service");
    return {
      ...base,
      canUpdate: true,
      ...(attempt === null ? {} : { attempt }),
      ...(yield* offered),
    };
  }).pipe(Effect.withSpan("HeadlessUpdate.meshStatus"));

  /**
   * systemd-run puts the update in a transient unit of its own. On macOS a one-shot job is
   * bootstrapped from a plist: `launchctl submit` keeps its job alive, so a failed update would
   * run again and again.
   */
  const detachCommand = Effect.fn("HeadlessUpdate.detachCommand")(function* (
    attemptId: string,
    release: string,
  ) {
    const noli = path.join(currentLink, "noli");
    // The job does not inherit a NOLI_HOME set only on the service.
    const homeArgs = ["--base-dir", config.baseDir];
    if (platform !== "darwin") {
      return {
        command: "systemd-run",
        args: [
          "--user",
          `--unit=noli-update-${attemptId}`,
          "--collect",
          "--quiet",
          "--",
          noli,
          "update",
          "--yes",
          "--release",
          release,
          ...homeArgs,
        ],
      };
    }
    const domain = `gui/${uid}`;
    const jobsDir = path.join(libDir, LAUNCHD_JOBS_DIR);
    // Earlier jobs have ended (no update runs now) but stay loaded until booted out.
    for (const name of yield* fs.readDirectory(jobsDir).pipe(Effect.orElseSucceed(() => []))) {
      if (!name.startsWith(LAUNCHD_JOB_PREFIX) || !name.endsWith(".plist")) continue;
      yield* runner
        .run({
          command: "launchctl",
          args: ["bootout", `${domain}/${name.slice(0, -".plist".length)}`],
          timeout: Duration.seconds(30),
        })
        .pipe(Effect.ignore);
      yield* fs.remove(path.join(jobsDir, name), { force: true }).pipe(Effect.ignore);
    }
    const label = `${LAUNCHD_JOB_PREFIX}${attemptId}`;
    const plistPath = path.join(jobsDir, `${label}.plist`);
    yield* fs.makeDirectory(jobsDir, { recursive: true, mode: 0o700 }).pipe(
      Effect.andThen(
        fs.writeFileString(
          plistPath,
          UserService.renderLaunchdJob({
            label,
            programArguments: [noli, "update", "--yes", "--release", release, ...homeArgs],
            environmentPath: environment.PATH ?? "/usr/bin:/bin",
            logPath: path.join(homeDir, "Library", "Logs", "codes.noli.update.log"),
          }),
          { mode: 0o600 },
        ),
      ),
      Effect.mapError(
        (cause) => new HeadlessUpdateDetachError({ command: "launchctl", exitCode: null, cause }),
      ),
    );
    return { command: "launchctl", args: ["bootstrap", domain, plistPath] };
  });

  const startUpdate = Effect.fnUntraced(function* (release: string | undefined) {
    // The last try failed, perhaps because the release it named is no longer the latest.
    if (requested !== undefined) offerCache = undefined;
    const status = yield* meshStatus;
    if (!status.canUpdate || meshUpdateRunning(status) || status.offer === undefined) {
      return status;
    }
    const to = status.offer.version;
    if (release !== undefined && release !== to) return status;
    if (status.desktop === true) {
      yield* askDesktopApp(to);
      return { ...status, attempt: { phase: "starting", to } };
    }
    const { command, args } = yield* detachCommand(NodeCrypto.randomUUID(), to);
    const result = yield* runner
      .run({ command, args, timeout: Duration.seconds(30) })
      .pipe(
        Effect.mapError(
          (cause) => new HeadlessUpdateDetachError({ command, exitCode: null, cause }),
        ),
      );
    if (result.code !== 0) {
      return yield* new HeadlessUpdateDetachError({
        command,
        exitCode: result.code === null ? null : Number(result.code),
      });
    }
    requested = { to, at: yield* Clock.currentTimeMillis, locked: false };
    return { ...status, attempt: { phase: "starting", to } };
  });
  const startDetached: HeadlessUpdate["Service"]["startDetached"] = (release) =>
    startUpdate(release).pipe(
      startPermit.withPermits(1),
      Effect.withSpan("HeadlessUpdate.startDetached"),
    );

  return HeadlessUpdate.of({
    status,
    check,
    install,
    rollback,
    resolve,
    settleLateStart,
    meshStatus,
    startDetached,
  });
});

export const layer = (
  options: {
    readonly healthTimeout: Duration.Input;
    readonly healthInterval: Duration.Input;
  } = { healthTimeout: HEALTH_TIMEOUT, healthInterval: Duration.seconds(1) },
) => Layer.effect(HeadlessUpdate, make(options));
