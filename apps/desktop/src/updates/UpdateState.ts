/**
 * The updater's view and the rules that change it: one offer, one install and one recovery at a
 * time. A port of the state half of Noli's `desktop_update/mod.rs`; transport and I/O live in
 * `DesktopUpdates.ts`, so these decisions are testable without Electron.
 */
import type {
  DesktopAppUpdateStatus,
  DesktopUpdateInstallResult,
  DesktopUpdatePhase,
  DesktopUpdateView,
} from "@noli/contracts";
import * as Clock from "effect/Clock";
import * as Duration from "effect/Duration";
import * as Effect from "effect/Effect";
import * as Option from "effect/Option";
import * as Schema from "effect/Schema";
import { msg } from "gt-i18n";

import { m } from "../i18n/messages.ts";
import { channelView, determiningChannel } from "./UpdateChannel.ts";
import type { DiscoveredOffer } from "./UpdateDiscovery.ts";
import type { InstallError } from "./UpdateInstall.ts";
import {
  type Attempt,
  DOCS_URL,
  isRecoveryPhase,
  type Journal,
  type LockedJournal,
} from "./UpdateJournal.ts";

export const HEALTH_TIMEOUT = Duration.seconds(180);

export class DesktopUpdatesError extends Schema.TaggedError<DesktopUpdatesError>()(
  "DesktopUpdatesError",
  {
    code: Schema.Literals(["check_unavailable", "unresolved_attempt", "settings_unavailable"]),
    message: Schema.String,
  },
) {}

export const isDesktopUpdatesError = Schema.is(DesktopUpdatesError);

export interface ActiveInstall {
  readonly id: string;
  readonly cancel: AbortController;
}

export type Admission =
  | { readonly _tag: "Refused"; readonly result: DesktopUpdateInstallResult }
  /** The same offer is already installing: accepted again, nothing new starts. */
  | { readonly _tag: "AlreadyRunning" }
  | { readonly _tag: "Admitted"; readonly active: ActiveInstall; readonly offer: DiscoveredOffer };

const recoveryView = (attempt: Attempt): NonNullable<DesktopUpdateView["recovery"]> => ({
  attemptId: attempt.id,
  fromVersion: attempt.from_version,
  toVersion: attempt.to_version,
  state: isRecoveryPhase(attempt.phase) ? attempt.phase : "interrupted",
  message: `${
    attempt.message ??
    m(
      msg(
        "Desktop update confirmation did not complete. Review the recovery instructions before changing versions.",
      ),
    )
  } ${m(msg`Your backup stays at ${{ path: attempt.backup_path }} after you acknowledge this attempt.`)}`,
  backupPath: attempt.backup_path,
  docsUrl: DOCS_URL,
});

/** The phases of `MeshUpdateStatus`, which a paired machine already knows how to show. */
const MESH_PHASES: Record<DesktopUpdatePhase, string> = {
  downloading: "downloading",
  verifying: "downloading",
  saving_drafts: "swapping",
  installing: "swapping",
  restarting: "restarting",
  confirming: "health_check",
};

/** What the bundled server answers a paired machine about this app's update. */
export function appUpdateStatus(view: DesktopUpdateView): DesktopAppUpdateStatus {
  const { install, offer, operation, recovery, failure } = view;
  return {
    version: 1,
    type: "appUpdate",
    // A failure that cannot be retried is settled on that machine; an install would be refused.
    canInstall:
      install.kind === "self" &&
      !install.requiresAdmin &&
      offer?.selfInstall !== false &&
      failure?.retryable !== false,
    offer: offer?.version ?? null,
    attempt:
      operation !== null
        ? { phase: MESH_PHASES[operation.phase], to: operation.version }
        : recovery !== null
          ? {
              phase: recovery.state === "interrupted" ? "interrupted" : "health_failed",
              to: recovery.toVersion,
            }
          : failure !== null && failure.version !== null
            ? { phase: failure.retryable ? "failed" : "interrupted", to: failure.version }
            : null,
  };
}

/**
 * Installs the release a paired machine's user clicked, and only while it is still the one this
 * app offers. Its session was checked by the bundled server.
 */
export const installRequestedRelease = Effect.fn("UpdateState.installRequestedRelease")(function* (
  release: string,
  state: UpdateState,
  install: (offerId: string) => Effect.Effect<DesktopUpdateInstallResult>,
) {
  const offer = state.view.offer;
  if (offer === null || offer.version !== release) {
    return { ok: false, code: "offer_changed" } satisfies DesktopUpdateInstallResult;
  }
  return yield* install(offer.id);
});

export class UpdateState {
  view: DesktopUpdateView;
  offer: DiscoveredOffer | null = null;
  /** False until startup detection finishes, and while updates are off. */
  available = false;
  /** Installs stay refused until the journal is read and any attempt is resolved. */
  unresolved = true;
  resolving = false;
  active: ActiveInstall | null = null;
  private readonly publishView: (view: DesktopUpdateView) => void;

  constructor(currentVersion: string, publishView: (view: DesktopUpdateView) => void) {
    this.publishView = publishView;
    this.view = {
      currentVersion,
      install: channelView(determiningChannel()),
      checking: false,
      checkedMs: null,
      checkError: null,
      offer: null,
      operation: null,
      failure: null,
      recovery: null,
      completed: null,
      automaticChecks: { enabled: true, lockedReason: null },
    };
  }

  update(patch: Partial<DesktopUpdateView>): void {
    this.view = { ...this.view, ...patch };
    this.publishView(this.view);
  }

  /** True when this call started a check; the error when checks are unavailable. */
  requestCheck(stopping: boolean, unavailableReason: string | null): boolean | DesktopUpdatesError {
    if (!this.available || stopping) {
      return new DesktopUpdatesError({
        code: "check_unavailable",
        message:
          unavailableReason ??
          m(
            msg(
              "Desktop update checks are not available right now. Try again after Noli starts, or reopen Noli.",
            ),
          ),
      });
    }
    if (this.view.checking) return false;
    this.update({ checking: true });
    return true;
  }

  finishCheck(
    nowMs: number,
    result:
      | { readonly ok: true; readonly offer: DiscoveredOffer | null }
      | { readonly ok: false; readonly message: string; readonly retryAtMs: number },
  ): void {
    if (!result.ok) {
      this.update({
        checking: false,
        checkedMs: nowMs,
        checkError: { message: result.message, retryAtMs: result.retryAtMs },
      });
      return;
    }
    const changed = this.view.offer?.id !== result.offer?.view.id;
    this.offer = result.offer;
    this.update({
      checking: false,
      checkedMs: nowMs,
      checkError: null,
      offer: result.offer?.view ?? null,
      // A failure only that machine can settle still stands, whatever is offered next.
      ...(changed && this.view.failure?.retryable !== false ? { failure: null } : {}),
    });
  }

  admit(offerId: string, stopping: boolean, newId: () => string): Admission {
    if (this.active !== null && this.view.operation?.offerId === offerId) {
      return { _tag: "AlreadyRunning" };
    }
    const refuse = (code: "offer_changed" | "busy" | "unresolved_attempt" | "unavailable") =>
      ({ _tag: "Refused", result: { ok: false, code } }) as const;
    const offer = this.offer;
    if (offer === null || offer.view.id !== offerId) return refuse("offer_changed");
    if (stopping || this.active !== null) return refuse("busy");
    if (this.unresolved) return refuse("unresolved_attempt");
    if (!offer.view.selfInstall || offer.payload === null) return refuse("unavailable");
    const active: ActiveInstall = { id: newId(), cancel: new AbortController() };
    this.active = active;
    this.update({
      failure: null,
      operation: {
        offerId,
        version: offer.view.version,
        phase: "downloading",
        downloadedBytes: 0,
        totalBytes: offer.payload.platform.size,
      },
    });
    return { _tag: "Admitted", active, offer };
  }

  /** Quitting while downloading or verifying drops the install; later phases must finish. */
  cancelStaging(): boolean {
    const phase = this.view.operation?.phase;
    if (this.active === null || (phase !== "downloading" && phase !== "verifying")) return false;
    this.active.cancel.abort();
    this.active = null;
    this.update({ operation: null });
    return true;
  }

  isActive(id: string): boolean {
    return this.active?.id === id;
  }

  progress(id: string, phase: DesktopUpdatePhase, downloadedBytes: number): void {
    const operation = this.view.operation;
    if (!this.isActive(id) || operation === null) return;
    this.update({ operation: { ...operation, phase, downloadedBytes } });
  }

  fail(id: string, error: InstallError): void {
    if (!this.isActive(id)) return;
    this.active = null;
    const operation = this.view.operation;
    if (error.unresolved) this.unresolved = true;
    this.update({
      operation: null,
      ...(error.recovery === null ? {} : { recovery: recoveryView(error.recovery) }),
      failure: {
        offerId: operation?.offerId ?? null,
        version: operation?.version ?? null,
        stage: error.stage,
        message: error.message,
        retryable: !error.unresolved,
      },
    });
  }

  journalFailure(message: string): void {
    this.update({
      failure: { offerId: null, version: null, stage: "install", message, retryable: false },
    });
  }

  showRecovery(attempt: Attempt): void {
    this.update({ recovery: recoveryView(attempt) });
  }
}

/**
 * Startup decides once, never replays: running the new version means confirm it; running the old
 * one means the install was interrupted; anything else failed its health check.
 */
export function classifyAttempt(
  attempt: Attempt,
  version: string,
  nowMs: number,
): { readonly attempt: Attempt; readonly confirm: boolean } {
  const updated = { ...attempt, updated_ms: nowMs };
  if (version === attempt.to_version) {
    return { attempt: { ...updated, phase: "confirming" }, confirm: true };
  }
  return version === attempt.from_version
    ? {
        attempt: {
          ...updated,
          phase: "interrupted",
          message: m(msg("The previous update was interrupted. Noli did not replay it.")),
        },
        confirm: false,
      }
    : {
        attempt: {
          ...updated,
          phase: "health_failed",
          message: m(
            msg("The running version does not match the recorded update. Noli did not replay it."),
          ),
        },
        confirm: false,
      };
}

export type BackendHealth =
  | { readonly _tag: "Connected"; readonly serverVersion: string }
  | { readonly _tag: "Failed"; readonly reason: string };

export interface ReconcileInput {
  readonly state: UpdateState;
  readonly journal: Journal | null;
  readonly version: string;
  /** Completes once the renderer can save drafts. */
  readonly rendererReady: Effect.Effect<void>;
  readonly isRendererReady: Effect.Effect<boolean>;
  /** Completes once the bundled server connected or failed. */
  readonly health: Effect.Effect<BackendHealth>;
  /** Completes when confirmation has waited long enough: `Effect.sleep(HEALTH_TIMEOUT)`. */
  readonly deadline: Effect.Effect<void>;
  readonly onConfirmed?: (attempt: Attempt) => Effect.Effect<void>;
}

const describe = (error: unknown) => (error instanceof Error ? error.message : String(error));

const journalError = (state: UpdateState, verb: "read" | "reconcile", detail: string) =>
  Effect.sync(() =>
    state.journalFailure(
      verb === "read"
        ? m(
            msg`Could not read the desktop update journal: ${{ detail }}. Close other copies of Noli, then reopen this copy.`,
          )
        : m(
            msg`Could not reconcile the desktop update journal: ${{ detail }}. Close other copies of Noli, then reopen this copy.`,
          ),
    ),
  );

const finishAttempt = Effect.fn("DesktopUpdates.finishAttempt")(function* (
  input: ReconcileInput,
  lock: LockedJournal,
  attempt: Attempt,
  successful: boolean,
) {
  const now = yield* Clock.currentTimeMillis;
  const written = yield* Effect.tryPromise({
    try: async () => {
      const finished = { ...attempt, updated_ms: now };
      if (!successful) {
        await lock.write(finished);
        return finished;
      }
      try {
        await lock.complete(finished, true);
        return finished;
      } catch (error) {
        const failed: Attempt = {
          ...finished,
          phase: "health_failed",
          message: m(
            msg`Could not finalize the update: ${{ detail: describe(error) }}. Review recovery before retrying.`,
          ),
        };
        await lock.write(failed);
        return failed;
      }
    },
    catch: describe,
  }).pipe(Effect.result);
  if (written._tag === "Failure") {
    input.state.update({ operation: null });
    return yield* journalError(input.state, "reconcile", written.failure);
  }
  const result = written.success;
  if (successful && result.phase !== "health_failed") {
    input.state.unresolved = false;
    input.state.update({
      operation: null,
      completed: { fromVersion: result.from_version, version: result.to_version },
    });
    if (input.onConfirmed !== undefined) yield* input.onConfirmed(result);
    return;
  }
  input.state.update({ operation: null, recovery: recoveryView(result) });
});

const confirmRunning = Effect.fn("DesktopUpdates.confirmRunning")(function* (
  input: ReconcileInput,
  lock: LockedJournal,
  attempt: Attempt,
) {
  input.state.update({
    operation: {
      offerId: attempt.offer_id,
      version: attempt.to_version,
      phase: "confirming",
      downloadedBytes: 0,
      totalBytes: null,
    },
  });
  const healthy = input.health.pipe(
    Effect.flatMap((health) => {
      if (health._tag === "Failed") {
        return Effect.fail(
          m(msg`The bundled server could not connect: ${{ reason: health.reason }}`),
        );
      }
      return health.serverVersion === attempt.to_version
        ? Effect.void
        : Effect.fail(
            m(
              msg`The bundled server reported ${{ serverVersion: health.serverVersion }}, not Noli ${{ version: attempt.to_version }}.`,
            ),
          );
    }),
  );
  const decision = yield* Effect.raceFirst(
    Effect.all([input.rendererReady, healthy], { concurrency: "unbounded", discard: true }).pipe(
      Effect.as(Option.some(undefined)),
    ),
    input.deadline.pipe(Effect.as(Option.none())),
  ).pipe(Effect.result);
  let message: string | null = null;
  if (decision._tag === "Failure") message = decision.failure;
  else if (Option.isNone(decision.success)) {
    message = (yield* input.isRendererReady)
      ? m(msg("The bundled server did not finish connecting within three minutes."))
      : m(msg("The Noli window did not become ready within three minutes."));
  }
  yield* finishAttempt(
    input,
    lock,
    message === null ? attempt : { ...attempt, phase: "health_failed", message },
    message === null,
  );
});

/** Reads the journal on startup and confirms, records or surfaces the last attempt. */
export const reconcile = Effect.fn("DesktopUpdates.reconcile")(function* (input: ReconcileInput) {
  const { journal, state } = input;
  if (journal === null) {
    state.unresolved = false;
    return;
  }
  const opened = yield* Effect.tryPromise({
    try: async () => {
      // Never create files during read-only discovery on a fresh install.
      if ((await journal.read()) === null) return null;
      let lock: LockedJournal;
      try {
        lock = await journal.lockExisting();
      } catch (error) {
        // A confirmation elsewhere may remove the journal after the read.
        if (
          typeof error === "object" &&
          error !== null &&
          "code" in error &&
          error.code === "ENOENT" &&
          (await journal.read()) === null
        ) {
          return null;
        }
        throw error;
      }
      const attempt = await lock.read().catch(async (error: unknown) => {
        await lock.release();
        throw error;
      });
      if (attempt === null) {
        await lock.release();
        return null;
      }
      return { lock, attempt };
    },
    catch: describe,
  }).pipe(Effect.result);
  if (opened._tag === "Failure") return yield* journalError(state, "read", opened.failure);
  if (opened.success === null) {
    state.unresolved = false;
    return;
  }
  const { lock, attempt } = opened.success;
  yield* Effect.gen(function* () {
    if (
      isRecoveryPhase(attempt.phase) &&
      !(attempt.phase === "relaunch_failed" && attempt.to_version === input.version)
    ) {
      state.showRecovery(attempt);
      return;
    }
    const classified = classifyAttempt(attempt, input.version, yield* Clock.currentTimeMillis);
    if (!classified.confirm) {
      return yield* finishAttempt(input, lock, classified.attempt, false);
    }
    const persisted = yield* Effect.tryPromise({
      try: () => lock.write(classified.attempt),
      catch: describe,
    }).pipe(Effect.result);
    if (persisted._tag === "Failure") {
      return yield* journalError(state, "reconcile", persisted.failure);
    }
    yield* confirmRunning(input, lock, classified.attempt);
  }).pipe(Effect.ensuring(Effect.promise(() => lock.release())));
});

/** Acknowledges a recovery notice; the backup it names is kept. */
export const resolveRecovery = Effect.fn("DesktopUpdates.resolveRecovery")(function* (
  state: UpdateState,
  journal: Journal | null,
  attemptId: string,
) {
  const conflict = (message: string) =>
    new DesktopUpdatesError({ code: "unresolved_attempt", message });
  if (state.resolving || state.view.recovery?.attemptId !== attemptId || journal === null) {
    return yield* conflict(
      m(msg("The recovery attempt changed. Review the current recovery details.")),
    );
  }
  state.resolving = true;
  yield* Effect.tryPromise({
    try: async () => {
      const lock = await journal.lockExisting();
      try {
        const attempt = await lock.read();
        if (attempt === null || attempt.id !== attemptId || !isRecoveryPhase(attempt.phase)) {
          throw new Error(
            m(msg("The recovery attempt changed. Review the current recovery details.")),
          );
        }
        await lock.complete(attempt, false);
      } finally {
        await lock.release();
      }
    },
    catch: (error) =>
      conflict(m(msg`Could not dismiss the interrupted update: ${{ detail: describe(error) }}`)),
  }).pipe(Effect.ensuring(Effect.sync(() => (state.resolving = false))));
  state.unresolved = false;
  state.update({ recovery: null, failure: null });
  return state.view;
});
