// oxlint-disable effecttsgo/node-builtin-import -- Replacing the running app needs fsync, renames, codesign and a detached relaunch at the adapter boundary.
// oxlint-disable effecttsgo/global-date -- Progress throttling and journal timestamps run in promise code at the adapter boundary.
/**
 * Download, verification, replacement and relaunch. A port of Noli's `desktop_update/install.rs`
 * with the work `tauri-plugin-updater` did for Noli written out: an AppImage is renamed over in
 * place, a macOS bundle is swapped with two renames the journal guards.
 */
import * as NodeChildProcess from "node:child_process";
import * as NodeCrypto from "node:crypto";
import * as NodeFSP from "node:fs/promises";
import type * as NodeHttp from "node:http";
import * as NodePath from "node:path";
import * as NodeUtil from "node:util";

import { DesktopUpdateStage } from "@noli/contracts";
import { stripAppImageRuntimeEnv } from "@noli/shared/appImageRuntimeEnv";
import { syncDir, syncFile } from "@noli/shared/fsync";
import type { UpdateFeed } from "@noli/shared/updateFeed";
import {
  checkPackage,
  createPayloadVerifier,
  type PayloadVerifier,
  UpdateManifestError,
  type VerifiedOffer,
} from "@noli/shared/updateManifest";
import * as Schema from "effect/Schema";
import { msg } from "gt-i18n";

import { m } from "../i18n/messages.ts";

import { extractAppArchive } from "./UpdateArchive.ts";
import { withoutAsar } from "./UpdateAsar.ts";
import {
  type FileIdentity,
  fileIdentity,
  sameIdentity,
  sameInstall,
  type UpdateInstall,
} from "./UpdateChannel.ts";
import { feedGet, isUpdateFetchError, overLimitMessage } from "./UpdateDiscovery.ts";
import { Attempt, type LockedJournal, type StagedPayload } from "./UpdateJournal.ts";

const execFile = NodeUtil.promisify(NodeChildProcess.execFile);

export const DOWNLOAD_TIMEOUT_MS = 15 * 60 * 1000;
const PROGRESS_INTERVAL_MS = 200;
const PACKAGE_PREFIX_BYTES = 64;

export class InstallError extends Schema.TaggedError<InstallError>()("InstallError", {
  stage: DesktopUpdateStage,
  message: Schema.String,
  /** The attempt needs the user's review; installs stay refused until it is resolved. */
  unresolved: Schema.Boolean,
  recovery: Schema.NullOr(Attempt),
}) {}

export const isInstallError = Schema.is(InstallError);
const isUpdateManifestError = Schema.is(UpdateManifestError);

export const installError = (
  stage: DesktopUpdateStage,
  message: string,
  unresolved = false,
  recovery: Attempt | null = null,
) => new InstallError({ stage, message, unresolved, recovery });

const describe = (error: unknown) => (error instanceof Error ? error.message : String(error));

/**
 * Streams the payload into `path`, verifying size, SHA-256 and the pinned signature as it goes,
 * then the package's magic bytes and architecture. Progress fires at most every 200 ms.
 */
export async function downloadAndVerify(input: {
  readonly feed: UpdateFeed;
  readonly payload: VerifiedOffer;
  readonly version: string;
  readonly path: string;
  readonly signal: AbortSignal;
  readonly onProgress: (bytes: number) => void;
  readonly onVerifying: () => void;
  readonly now?: () => number;
}): Promise<void> {
  const { platform } = input.payload;
  const now = input.now ?? Date.now;
  let verifier: PayloadVerifier;
  try {
    verifier = createPayloadVerifier(platform, input.version, input.feed.publicKey);
  } catch (error) {
    throw installError("verify", verificationMessage(error));
  }
  const signal = AbortSignal.any([input.signal, AbortSignal.timeout(DOWNLOAD_TIMEOUT_MS)]);
  let response: NodeHttp.IncomingMessage;
  try {
    response = await feedGet(input.feed, platform.url, platform.size, signal);
  } catch (error) {
    throw installError("download", describe(error));
  }
  const file = await NodeFSP.open(input.path, "w");
  const prefix = Buffer.alloc(PACKAGE_PREFIX_BYTES);
  let bytes = 0;
  let last = now();
  try {
    for await (const chunk of response as AsyncIterable<Buffer>) {
      if (bytes + chunk.byteLength > platform.size) {
        throw installError("verify", overLimitMessage());
      }
      if (bytes < PACKAGE_PREFIX_BYTES) chunk.copy(prefix, bytes, 0, PACKAGE_PREFIX_BYTES - bytes);
      bytes += chunk.byteLength;
      verifier.update(chunk);
      await file.write(chunk);
      if (now() - last >= PROGRESS_INTERVAL_MS) {
        input.onProgress(bytes);
        last = now();
      }
    }
    await file.sync();
  } catch (error) {
    response.destroy();
    if (isInstallError(error)) throw error;
    if (isUpdateManifestError(error)) throw installError("verify", verificationMessage(error));
    if (signal.aborted && !input.signal.aborted) {
      throw installError("download", m(msg("The update download timed out. Try again.")));
    }
    throw installError(
      "download",
      isUpdateFetchError(error)
        ? error.message
        : m(msg("The update download was interrupted. Try again.")),
    );
  } finally {
    await file.close();
  }
  if (bytes !== platform.size) {
    throw installError(
      "verify",
      m(
        msg`The update download was ${{ bytes: String(bytes) }} bytes; expected ${{ size: String(platform.size) }}.`,
      ),
    );
  }
  input.onVerifying();
  try {
    verifier.finish();
    checkPackage(input.payload.target, prefix.subarray(0, Math.min(bytes, PACKAGE_PREFIX_BYTES)));
  } catch (error) {
    throw installError("verify", verificationMessage(error));
  }
}

/** A manifest refusal is named by its stable code; anything else keeps its own message. */
const verificationMessage = (error: unknown) =>
  isUpdateManifestError(error)
    ? m(msg`The downloaded update did not pass verification (${{ code: error.code }}).`)
    : describe(error);

export async function checkImageIdentity(
  executable: string,
  expected: FileIdentity | null,
): Promise<void> {
  if (!sameIdentity(expected, await fileIdentity(executable))) {
    throw installError(
      "install",
      m(msg("Noli was replaced while it was open. Reopen it and check for updates again.")),
    );
  }
}

const replacementPrefix = (install: UpdateInstall) =>
  `.${NodePath.basename(install.root)}.noli-new-`;

/** Removes replacements a crash left beside the install. Call only while holding the journal lock. */
export async function sweepReplacements(install: UpdateInstall): Promise<void> {
  const dir = NodePath.dirname(install.root);
  const prefix = replacementPrefix(install);
  const entries = await NodeFSP.readdir(dir).catch(() => []);
  for (const entry of entries) {
    if (entry.startsWith(prefix)) {
      const remove = () => NodeFSP.rm(NodePath.join(dir, entry), { recursive: true, force: true });
      await (install.package === "mac-app" ? withoutAsar(remove) : remove());
    }
  }
}

/** A verified replacement placed beside the install, on the same volume, ready to rename. */
export interface Replacement {
  readonly path: string;
  readonly discard: () => Promise<void>;
}

/** Moves the verified AppImage beside the target, executable and synced. */
export async function placeAppImage(staged: string, install: UpdateInstall): Promise<Replacement> {
  const path = NodePath.join(
    NodePath.dirname(install.root),
    `${replacementPrefix(install)}${NodeCrypto.randomBytes(6).toString("hex")}`,
  );
  // The journal sits beside the AppImage, so this rename stays on one volume.
  await NodeFSP.rename(staged, path);
  try {
    await NodeFSP.chmod(path, 0o755);
    await syncFile(path);
  } catch (error) {
    await NodeFSP.rm(path, { force: true });
    throw error;
  }
  return { path, discard: () => NodeFSP.rm(path, { force: true }) };
}

const teamIdentifier = async (bundle: string): Promise<string | null> => {
  const { stderr } = await execFile("/usr/bin/codesign", ["-dv", "--verbose=2", bundle]);
  const match = /^TeamIdentifier=(.+)$/m.exec(stderr);
  return match === null || match[1] === "not set" ? null : match[1]!.trim();
};

/**
 * Same team only. Two ad-hoc bundles (no team on either side) pass only for the qualification
 * feed, so CI can qualify unsigned builds; an ad-hoc payload never replaces a signed app.
 */
export const sameTeam = (running: string | null, next: string | null, qualification: boolean) =>
  running === next && (running !== null || qualification);

/**
 * Unpacks the bundle beside the running one, then requires a valid deep signature from the same
 * team as the running app.
 */
export async function placeMacApp(
  staged: string,
  install: UpdateInstall,
  qualification: boolean,
): Promise<Replacement> {
  const container = NodePath.join(
    NodePath.dirname(install.root),
    `${replacementPrefix(install)}${NodeCrypto.randomBytes(6).toString("hex")}`,
  );
  await NodeFSP.mkdir(container, { mode: 0o700 });
  const discard = () => withoutAsar(() => NodeFSP.rm(container, { recursive: true, force: true }));
  try {
    const bundle = await withoutAsar(() => extractAppArchive(staged, container));
    try {
      await execFile("/usr/bin/codesign", ["--verify", "--deep", "--strict", bundle]);
    } catch (error) {
      throw new Error(
        m(msg`The update's code signature is not valid: ${{ detail: describe(error) }}`),
        { cause: error },
      );
    }
    const [running, next] = await Promise.all([
      teamIdentifier(install.root),
      teamIdentifier(bundle),
    ]);
    if (!sameTeam(running, next, qualification)) {
      throw new Error(m(msg("The update is not signed by the same team as this copy of Noli.")));
    }
    await NodeFSP.chmod(container, 0o755);
    return { path: bundle, discard };
  } catch (error) {
    await discard();
    throw error;
  }
}

/** Renames the verified AppImage over the install, then syncs its folder. */
export async function swapAppImage(
  replacement: Replacement,
  install: UpdateInstall,
): Promise<void> {
  await NodeFSP.rename(replacement.path, install.root);
  await syncDir(NodePath.dirname(install.root));
}

/**
 * Two renames: the running bundle aside, the new one into place. Node has no atomic exchange;
 * the journal's attempt and backup cover a crash between them.
 */
export async function swapMacApp(
  replacement: Replacement,
  install: UpdateInstall,
  attemptId: string,
): Promise<void> {
  const parent = NodePath.dirname(install.root);
  const aside = NodePath.join(parent, `${replacementPrefix(install)}old-${attemptId}`);
  await NodeFSP.rename(install.root, aside);
  try {
    await NodeFSP.rename(replacement.path, install.root);
  } catch (error) {
    await NodeFSP.rename(aside, install.root);
    throw error;
  }
  await syncDir(parent);
  await withoutAsar(() => NodeFSP.rm(aside, { recursive: true, force: true })).catch(
    () => undefined,
  );
  await replacement.discard().catch(() => undefined);
}

export interface HandoffInput {
  readonly staged: StagedPayload;
  readonly replacement: Replacement;
  readonly install: UpdateInstall;
  /** The running executable's identity when Noli started. */
  readonly identity: FileIdentity | null;
  readonly attemptId: string;
  readonly offerId: string;
  readonly fromVersion: string;
  readonly toVersion: string;
  /** Detects the install again; the handoff refuses if it moved. */
  readonly redetect: () => Promise<UpdateInstall | null>;
}

/**
 * Records the attempt and its backup, replaces the install and makes it durable. Backends must
 * already be stopped. On success the caller holds the lock until it relaunches.
 */
export async function handoff(
  input: HandoffInput,
): Promise<{ readonly lock: LockedJournal; readonly attempt: Attempt }> {
  const { install } = input;
  if (!sameInstall(await input.redetect(), install)) {
    throw installError(
      "install",
      m(msg("Noli's install location changed. Reopen Noli and check again.")),
    );
  }
  const lock = await input.staged.close();
  try {
    await checkImageIdentity(install.executable, input.identity);
    let attempt: Attempt;
    try {
      attempt = await lock.start(
        input.attemptId,
        input.offerId,
        input.fromVersion,
        input.toVersion,
      );
    } catch (error) {
      throw installError(
        "install",
        m(msg`Could not save the update handoff and backup: ${{ detail: describe(error) }}`),
        true,
      );
    }
    if (!sameIdentity(input.identity, await fileIdentity(install.executable))) {
      throw await failHandoff(
        lock,
        attempt,
        installError(
          "install",
          m(msg("Noli was replaced while it was open. Reopen it and check for updates again.")),
        ),
        false,
      );
    }
    try {
      if (install.package === "appimage") await swapAppImage(input.replacement, install);
      else await swapMacApp(input.replacement, install, attempt.id);
    } catch (error) {
      // In a failed rollback, never discard the only backup or allow a second installer.
      const restored =
        install.package === "appimage"
          ? await filesMatch(attempt.install_path, attempt.backup_path).catch(() => false)
          : sameIdentity(input.identity, await fileIdentity(install.executable));
      throw await failHandoff(
        lock,
        attempt,
        installError(
          "install",
          m(msg`Could not replace Noli with the update: ${{ detail: describe(error) }}`),
        ),
        restored,
      );
    }
    try {
      if (install.package === "appimage") await syncFile(install.root);
      else await syncDir(install.root);
      await syncDir(NodePath.dirname(install.root));
    } catch (error) {
      throw await failHandoff(
        lock,
        attempt,
        installError(
          "install",
          m(msg`Could not make the replacement durable: ${{ detail: describe(error) }}`),
        ),
        false,
      );
    }
    return { lock, attempt };
  } catch (error) {
    await lock.release();
    throw error;
  }
}

/** Byte-for-byte comparison, streamed. */
export async function filesMatch(a: string, b: string): Promise<boolean> {
  const [left, right] = await Promise.all([NodeFSP.open(a, "r"), NodeFSP.open(b, "r")]);
  try {
    const [leftStat, rightStat] = await Promise.all([left.stat(), right.stat()]);
    if (leftStat.size !== rightStat.size) return false;
    const leftBuffer = Buffer.alloc(1 << 16);
    const rightBuffer = Buffer.alloc(1 << 16);
    for (;;) {
      const [l, r] = await Promise.all([left.read(leftBuffer), right.read(rightBuffer)]);
      if (l.bytesRead !== r.bytesRead) return false;
      if (l.bytesRead === 0) return true;
      if (!leftBuffer.subarray(0, l.bytesRead).equals(rightBuffer.subarray(0, r.bytesRead))) {
        return false;
      }
    }
  } finally {
    await Promise.all([left.close(), right.close()]);
  }
}

/**
 * Once the original image is verified intact there is nothing to recover. A failed rollback can
 * still need the backup while the old app is open, so its attempt stays for review.
 */
export async function failHandoff(
  lock: LockedJournal,
  attempt: Attempt,
  error: InstallError,
  restored: boolean,
  nowMs: number = Date.now(),
): Promise<InstallError> {
  if (restored) {
    const completed = await lock.complete(attempt, true).then(
      () => true,
      () => false,
    );
    if (completed) return error;
  }
  const interrupted: Attempt = {
    ...attempt,
    phase: "interrupted",
    updated_ms: nowMs,
    message: `${error.message} ${m(
      msg(
        "The update could not cleanly release its handoff. Keep the backup and review recovery before retrying.",
      ),
    )}`,
  };
  await lock.write(interrupted).catch(() => undefined);
  return installError(error.stage, error.message, true, interrupted);
}

// Electron holds the AppImage runtime's keepalive pipe and some files without O_CLOEXEC; a
// relaunched AppImage inherits them, so old runtimes and FUSE mounts never exit. bash (AppRun
// already needs it; dash cannot close multi-digit fds) closes them before exec'ing the AppImage.
// -p skips BASH_ENV and exported functions in the helper only; the AppImage still receives both.
const CLOSE_INHERITED_FDS_THEN_EXEC =
  'for fd in /proc/self/fd/*; do fd=${fd##*/}; case $fd in *[!0-9]*|[012]) ;; *) eval "exec $fd>&-" ;; esac; done; exec "$@"';

// The new process starts only after this one has exited, so it never meets this app's home, its
// control socket or its backends. Bounded at one minute in case the old process cannot exit.
const waitForExit = (pid: number) =>
  `i=0; while kill -0 ${pid} 2>/dev/null && [ $i -lt 600 ]; do sleep 0.1; i=$((i+1)); done; `;

export interface RelaunchCommand {
  readonly command: string;
  readonly args: ReadonlyArray<string>;
  readonly cwd: string | undefined;
  readonly env: NodeJS.ProcessEnv;
}

/**
 * `switches` are the command-line arguments the new build keeps, chosen as the lifecycle's own
 * relaunch chooses them (`relaunchArguments`), so `--no-sandbox` and the like survive an update.
 */
export function relaunchCommand(
  install: UpdateInstall,
  env: NodeJS.ProcessEnv,
  pid: number,
  owdIsDirectory: boolean,
  switches: ReadonlyArray<string>,
): RelaunchCommand {
  if (install.package === "appimage") {
    const owd = env.OWD;
    const cleaned = { ...stripAppImageRuntimeEnv(env) };
    for (const key of ["APPIMAGE", "APPDIR", "ARGV0", "OWD"]) delete cleaned[key];
    return {
      command: "bash",
      args: [
        "-p",
        "-c",
        waitForExit(pid) + CLOSE_INHERITED_FDS_THEN_EXEC,
        install.executable,
        install.executable,
        ...switches,
      ],
      cwd:
        owd !== undefined && NodePath.isAbsolute(owd) && owdIsDirectory
          ? owd
          : NodePath.dirname(install.root),
      env: cleaned,
    };
  }
  // The swapped bundle sits at the same path; `open -n` starts it as a fresh app.
  return {
    command: "/bin/sh",
    args: [
      "-c",
      `${waitForExit(pid)}bundle=$1; shift; exec /usr/bin/open -n "$bundle" --args "$@"`,
      "sh",
      install.root,
      ...switches,
    ],
    cwd: undefined,
    env,
  };
}

/** Starts the new build once this process exits; resolves when the helper has started. */
export async function relaunch(
  install: UpdateInstall,
  env: NodeJS.ProcessEnv,
  pid: number,
  switches: ReadonlyArray<string>,
): Promise<void> {
  const owdIsDirectory =
    env.OWD !== undefined &&
    (await NodeFSP.stat(env.OWD).then(
      (stat) => stat.isDirectory(),
      () => false,
    ));
  const command = relaunchCommand(install, env, pid, owdIsDirectory, switches);
  const { promise, resolve, reject } = Promise.withResolvers<void>();
  const child = NodeChildProcess.spawn(command.command, [...command.args], {
    cwd: command.cwd,
    env: command.env,
    detached: true,
    stdio: "ignore",
  });
  child.once("spawn", () => {
    child.unref();
    resolve();
  });
  child.once("error", reject);
  return promise;
}
