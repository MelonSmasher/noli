import type {
  DesktopUpdateInstallChannel,
  DesktopUpdateInstallResult,
  DesktopUpdateOffer,
  DesktopUpdatePhase,
  DesktopUpdateView,
} from "@noli/contracts";
import { mSource, msg } from "gt-react";

import type { MessageResolver } from "../i18n/messages";

type Recovery = NonNullable<DesktopUpdateView["recovery"]>;
type Failure = NonNullable<DesktopUpdateView["failure"]>;

export type DesktopUpdatesError =
  | {
      readonly kind: "check" | "install" | "resolve" | "settings";
      readonly detail: string | null;
    }
  | { readonly kind: Extract<DesktopUpdateInstallResult, { ok: false }>["code"] };

/** What this window adds to the desktop's view. Dismissals live in memory: a relaunch offers again. */
export interface DesktopUpdatesLocal {
  /** The offer whose install request is waiting for the desktop to admit it. */
  readonly pending: string | null;
  /** A check the user asked for; background checks never show the notice. */
  readonly checking: boolean;
  readonly resolving: boolean;
  readonly error: DesktopUpdatesError | null;
  readonly dismissedOffers: ReadonlyArray<string>;
  readonly dismissedCompletion: string | null;
  /** The automatic-checks choice sent to the desktop and not yet confirmed by a view. */
  readonly automaticChecks: boolean | null;
}

export interface DesktopUpdatesState {
  readonly view: DesktopUpdateView | null;
  readonly local: DesktopUpdatesLocal;
}

export const INITIAL_DESKTOP_UPDATES_STATE: DesktopUpdatesState = {
  view: null,
  local: {
    pending: null,
    checking: false,
    resolving: false,
    error: null,
    dismissedOffers: [],
    dismissedCompletion: null,
    automaticChecks: null,
  },
};

export interface DesktopUpdateProgress {
  readonly version: string;
  /** Null while the install request waits to be admitted. */
  readonly phase: DesktopUpdatePhase | null;
  readonly downloadedBytes: number;
  readonly totalBytes: number | null;
}

export type DesktopUpdateOfferNote =
  | { readonly kind: "admin" }
  /** The release is offered as a link; `reason` is the desktop's, or null when the release has no payload. */
  | { readonly kind: "link"; readonly reason: string | null };

export interface DesktopUpdateOfferCard {
  readonly offer: DesktopUpdateOffer;
  readonly failure: Failure | null;
  readonly action: "install" | "retry" | null;
  readonly note: DesktopUpdateOfferNote | null;
}

export type DesktopUpdateCheckCard =
  | { readonly kind: "checking" }
  | { readonly kind: "error"; readonly message: string | null };

export interface DesktopUpdateNotice {
  readonly recovery: Recovery | null;
  readonly completion: string | null;
  readonly progress: DesktopUpdateProgress | null;
  readonly offer: DesktopUpdateOfferCard | null;
  readonly check: DesktopUpdateCheckCard | null;
  readonly error: DesktopUpdatesError | null;
}

/** What the sidebar notice's one line says, most urgent first. */
export type DesktopUpdateHeadline =
  | { readonly kind: "recovery" }
  | { readonly kind: "progress"; readonly phase: DesktopUpdatePhase | null }
  | { readonly kind: "offer" | "failed"; readonly offerId: string; readonly version: string }
  | { readonly kind: "checking" }
  | { readonly kind: "check_error" }
  | { readonly kind: "completed"; readonly version: string }
  | { readonly kind: "error" };

/** A failure belongs to the current offer, or to no offer at all. */
export function currentFailure(view: DesktopUpdateView): Failure | null {
  const { failure, offer } = view;
  if (failure === null) return null;
  return failure.offerId === null || offer === null || failure.offerId === offer.id
    ? failure
    : null;
}

export function isOfferBusy(view: DesktopUpdateView, local: DesktopUpdatesLocal): boolean {
  return view.operation !== null || (view.offer !== null && local.pending === view.offer.id);
}

export function desktopUpdateProgress(
  view: DesktopUpdateView,
  local: DesktopUpdatesLocal,
): DesktopUpdateProgress | null {
  const { operation, offer } = view;
  if (operation !== null) {
    return {
      version: operation.version,
      phase: operation.phase,
      downloadedBytes: operation.downloadedBytes,
      totalBytes: operation.totalBytes,
    };
  }
  return offer !== null && local.pending === offer.id
    ? { version: offer.version, phase: null, downloadedBytes: 0, totalBytes: null }
    : null;
}

export function offerNote(
  install: DesktopUpdateInstallChannel,
  offer: DesktopUpdateOffer,
): DesktopUpdateOfferNote | null {
  if (!offer.selfInstall)
    return { kind: "link", reason: install.kind === "self" ? null : install.reason };
  return install.kind === "self" && install.requiresAdmin ? { kind: "admin" } : null;
}

export function describeOffer(view: DesktopUpdateView): DesktopUpdateOfferCard | null {
  const { offer } = view;
  if (offer === null) return null;
  const failure = currentFailure(view);
  const action = !offer.selfInstall
    ? null
    : failure === null
      ? "install"
      : failure.retryable
        ? "retry"
        : null;
  return { offer, failure, action, note: offerNote(view.install, offer) };
}

/** The sidebar notice, or null when there is nothing to show. Ports Noli's `visible` and card rules. */
export function describeDesktopUpdateNotice(
  view: DesktopUpdateView | null,
  local: DesktopUpdatesLocal,
): DesktopUpdateNotice | null {
  if (view === null) return null;
  const completedVersion = view.completed?.version ?? null;
  const completion = completedVersion !== local.dismissedCompletion ? completedVersion : null;
  const dismissed = view.offer !== null && local.dismissedOffers.includes(view.offer.id);
  const busy = isOfferBusy(view, local);
  const failure = currentFailure(view);
  const visible =
    view.recovery !== null ||
    busy ||
    completion !== null ||
    (view.offer !== null
      ? !dismissed
      : failure !== null || view.checkError !== null || local.checking || local.error !== null);
  if (!visible) return null;
  if (view.recovery !== null) {
    return {
      recovery: view.recovery,
      completion: null,
      progress: null,
      offer: null,
      check: null,
      error: local.error,
    };
  }
  const showOffer = (view.offer !== null && !dismissed) || busy;
  const checking = view.checking || local.checking;
  const check: DesktopUpdateCheckCard | null =
    showOffer ||
    view.offer !== null ||
    !(view.checkError !== null || checking || failure !== null || local.error !== null)
      ? null
      : checking
        ? { kind: "checking" }
        : { kind: "error", message: failure?.message ?? view.checkError?.message ?? null };
  return {
    recovery: null,
    completion,
    progress: showOffer && busy ? desktopUpdateProgress(view, local) : null,
    offer: showOffer && !busy ? describeOffer(view) : null,
    check,
    error: local.error,
  };
}

export function desktopUpdateHeadline(notice: DesktopUpdateNotice): DesktopUpdateHeadline {
  const { recovery, progress, offer, check, completion } = notice;
  if (recovery !== null) return { kind: "recovery" };
  if (progress !== null) return { kind: "progress", phase: progress.phase };
  if (offer !== null) {
    return {
      kind: offer.failure === null ? "offer" : "failed",
      offerId: offer.offer.id,
      version: offer.offer.version,
    };
  }
  if (check !== null) return { kind: check.kind === "checking" ? "checking" : "check_error" };
  if (completion !== null) return { kind: "completed", version: completion };
  return { kind: "error" };
}

export function isWarningHeadline(headline: DesktopUpdateHeadline): boolean {
  return (
    headline.kind === "recovery" ||
    headline.kind === "failed" ||
    headline.kind === "check_error" ||
    headline.kind === "error"
  );
}

export function canCheckForDesktopUpdate(state: DesktopUpdatesState): boolean {
  return state.view !== null && !state.view.checking && !state.local.checking;
}

export function canInstallDesktopUpdate(state: DesktopUpdatesState, offerId: string): boolean {
  const { view, local } = state;
  return (
    view !== null &&
    local.pending === null &&
    view.operation === null &&
    view.recovery === null &&
    view.offer?.id === offerId &&
    view.offer.selfInstall
  );
}

export function canResolveDesktopUpdateRecovery(
  state: DesktopUpdatesState,
  attemptId: string,
): boolean {
  return !state.local.resolving && state.view?.recovery?.attemptId === attemptId;
}

/** The switch shows the choice just made until the desktop confirms or refuses it. */
export function automaticChecksSwitch(state: DesktopUpdatesState): {
  readonly checked: boolean;
  readonly disabled: boolean;
  readonly lockedReason: string | null;
} {
  const automaticChecks = state.view?.automaticChecks ?? null;
  const lockedReason = automaticChecks?.lockedReason ?? null;
  return {
    checked: state.local.automaticChecks ?? automaticChecks?.enabled ?? false,
    disabled:
      automaticChecks === null || lockedReason !== null || state.local.automaticChecks !== null,
    lockedReason,
  };
}

export function dismissOffer(local: DesktopUpdatesLocal, offerId: string): DesktopUpdatesLocal {
  return local.dismissedOffers.includes(offerId)
    ? { ...local, error: null }
    : { ...local, dismissedOffers: [...local.dismissedOffers, offerId], error: null };
}

export function dismissCompletion(
  local: DesktopUpdatesLocal,
  version: string,
): DesktopUpdatesLocal {
  return { ...local, dismissedCompletion: version };
}

/** A refused install, other than a changed offer, which re-reads the state instead. */
export function installRefusal(result: DesktopUpdateInstallResult): DesktopUpdatesError | null {
  return result.ok || result.code === "offer_changed" ? null : { kind: result.code };
}

export function desktopUpdatePhaseLabel(
  phase: DesktopUpdatePhase | null,
  resolve: MessageResolver = mSource,
): string {
  switch (phase) {
    case null:
      return resolve(msg("Starting update…"));
    case "downloading":
      return resolve(msg("Downloading…"));
    case "verifying":
      return resolve(msg("Verifying…"));
    case "saving_drafts":
      return resolve(msg("Saving drafts…"));
    case "installing":
      return resolve(msg("Installing…"));
    case "restarting":
      return resolve(msg("Restarting…"));
    case "confirming":
      return resolve(msg("Confirming the update…"));
  }
}

export function desktopUpdateHeadlineTitle(
  headline: DesktopUpdateHeadline,
  resolve: MessageResolver = mSource,
): string {
  switch (headline.kind) {
    case "recovery":
      return resolve(msg("Update interrupted"));
    case "progress":
      return desktopUpdatePhaseLabel(headline.phase, resolve);
    case "offer":
      return resolve(msg`Update to ${{ version: headline.version }}`);
    case "failed":
      return resolve(msg`Update to ${{ version: headline.version }} failed`);
    case "checking":
      return resolve(msg("Checking for updates…"));
    case "check_error":
      return resolve(msg("Could not check for updates"));
    case "completed":
      return resolve(msg`Updated to ${{ version: headline.version }}`);
    case "error":
      return resolve(msg("Software update needs attention"));
  }
}

export function desktopUpdatesErrorMessage(
  error: DesktopUpdatesError,
  resolve: MessageResolver = mSource,
): string {
  switch (error.kind) {
    case "check":
      return error.detail ?? resolve(msg("Could not check for updates. Try again."));
    case "install":
      return error.detail ?? resolve(msg("Could not start the update. Try again."));
    case "resolve":
      return error.detail ?? resolve(msg("Could not dismiss the interrupted update. Try again."));
    case "settings":
      return error.detail ?? resolve(msg("Could not change automatic update checks. Try again."));
    case "offer_changed":
      return resolve(msg("The release changed. Wait for the next update check and try again."));
    case "busy":
      return resolve(msg("Another update is already running."));
    case "unresolved_attempt":
      return resolve(msg("Dismiss the interrupted update first."));
    case "unavailable":
      return resolve(msg("This copy of Noli cannot update itself."));
  }
}

export function offerNoteMessage(
  note: DesktopUpdateOfferNote,
  resolve: MessageResolver = mSource,
): string {
  if (note.kind === "admin") {
    return resolve(msg("macOS will ask for an administrator password to replace Noli."));
  }
  return (
    note.reason ??
    resolve(
      msg("This release cannot be installed automatically. Download it from its release page."),
    )
  );
}

/** How this copy of Noli is updated, for Settings. The reason is the desktop's own text. */
export function installChannelSummary(
  install: DesktopUpdateInstallChannel,
  resolve: MessageResolver = mSource,
): { readonly title: string; readonly detail: string | null } {
  switch (install.kind) {
    case "self":
      return {
        title: resolve(msg("Noli installs updates itself and relaunches.")),
        detail: install.requiresAdmin
          ? resolve(msg("macOS will ask for an administrator password to replace Noli."))
          : null,
      };
    case "link":
      return {
        title: resolve(msg("Updates open the release page to download.")),
        detail: install.reason,
      };
    case "managed":
      return {
        title: resolve(msg("Updates are managed outside Noli.")),
        detail: install.reason,
      };
  }
}
