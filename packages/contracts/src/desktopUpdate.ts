/**
 * Noli's desktop updater, seen from the renderer (port plan, section 8.2). The view mirrors Noli's
 * `DesktopUpdateView`, so its UI states carry over: one offer at a time, one install at a time, and
 * a recovery notice that only the user dismisses.
 */
import * as Schema from "effect/Schema";

export const DesktopUpdateInstallChannel = Schema.Union([
  Schema.Struct({ kind: Schema.Literal("self"), requiresAdmin: Schema.Boolean }),
  Schema.Struct({ kind: Schema.Literal("link"), reason: Schema.String }),
  Schema.Struct({ kind: Schema.Literal("managed"), reason: Schema.String }),
]);
export type DesktopUpdateInstallChannel = typeof DesktopUpdateInstallChannel.Type;

export const DesktopUpdateOffer = Schema.Struct({
  /** Hash of the release's tag, target, digest and signature; a stale id is refused. */
  id: Schema.String,
  version: Schema.String,
  tag: Schema.String,
  releaseUrl: Schema.String,
  publishedMs: Schema.NullOr(Schema.Number),
  /** False when the release has no payload this app can install itself: offered as a link. */
  selfInstall: Schema.Boolean,
});
export type DesktopUpdateOffer = typeof DesktopUpdateOffer.Type;

export const DesktopUpdatePhase = Schema.Literals([
  "downloading",
  "verifying",
  "saving_drafts",
  "installing",
  "restarting",
  "confirming",
]);
export type DesktopUpdatePhase = typeof DesktopUpdatePhase.Type;

export const DesktopUpdateStage = Schema.Literals([
  "download",
  "verify",
  "drafts",
  "install",
  "relaunch",
]);
export type DesktopUpdateStage = typeof DesktopUpdateStage.Type;

export const DesktopUpdateRecoveryState = Schema.Literals([
  "interrupted",
  "relaunch_failed",
  "health_failed",
]);
export type DesktopUpdateRecoveryState = typeof DesktopUpdateRecoveryState.Type;

export const DesktopUpdateView = Schema.Struct({
  currentVersion: Schema.String,
  install: DesktopUpdateInstallChannel,
  checking: Schema.Boolean,
  checkedMs: Schema.NullOr(Schema.Number),
  checkError: Schema.NullOr(
    Schema.Struct({ message: Schema.String, retryAtMs: Schema.NullOr(Schema.Number) }),
  ),
  offer: Schema.NullOr(DesktopUpdateOffer),
  operation: Schema.NullOr(
    Schema.Struct({
      offerId: Schema.String,
      version: Schema.String,
      phase: DesktopUpdatePhase,
      downloadedBytes: Schema.Number,
      totalBytes: Schema.NullOr(Schema.Number),
    }),
  ),
  failure: Schema.NullOr(
    Schema.Struct({
      offerId: Schema.NullOr(Schema.String),
      version: Schema.NullOr(Schema.String),
      stage: DesktopUpdateStage,
      message: Schema.String,
      retryable: Schema.Boolean,
    }),
  ),
  recovery: Schema.NullOr(
    Schema.Struct({
      attemptId: Schema.String,
      fromVersion: Schema.String,
      toVersion: Schema.String,
      state: DesktopUpdateRecoveryState,
      message: Schema.String,
      backupPath: Schema.String,
      docsUrl: Schema.String,
    }),
  ),
  completed: Schema.NullOr(Schema.Struct({ fromVersion: Schema.String, version: Schema.String })),
  /**
   * Scheduled checks. Off means no check runs until the user asks for one; `lockedReason` is set
   * when the managed policy decides and the user cannot change it.
   */
  automaticChecks: Schema.Struct({
    enabled: Schema.Boolean,
    lockedReason: Schema.NullOr(Schema.String),
  }),
});
export type DesktopUpdateView = typeof DesktopUpdateView.Type;

export const DesktopUpdateInstallResult = Schema.Union([
  Schema.Struct({ ok: Schema.Literal(true) }),
  Schema.Struct({
    ok: Schema.Literal(false),
    code: Schema.Literals(["offer_changed", "busy", "unresolved_attempt", "unavailable"]),
  }),
]);
export type DesktopUpdateInstallResult = typeof DesktopUpdateInstallResult.Type;

/** Main window only. Checks read metadata; nothing downloads before `install`. */
export interface DesktopUpdatesBridge {
  getState: () => Promise<DesktopUpdateView>;
  check: () => Promise<DesktopUpdateView>;
  /** Accepts once the install is admitted; progress arrives through `onState`. */
  install: (offerId: string) => Promise<DesktopUpdateInstallResult>;
  /** Acknowledges a recovery notice; the backup it names is kept. */
  resolveRecovery: (attemptId: string) => Promise<DesktopUpdateView>;
  /** Turns scheduled checks on or off for this install; rejects when the managed policy decides. */
  setAutomaticChecks: (enabled: boolean) => Promise<DesktopUpdateView>;
  onState: (listener: (view: DesktopUpdateView) => void) => () => void;
  /** The renderer saves unsent drafts before the app is replaced; the install waits for it. */
  onSaveDrafts: (listener: () => Promise<void>) => () => void;
}
