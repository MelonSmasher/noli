import { thrownErrorMessage } from "@noli/client-runtime/errors";
import type { DesktopUpdateView, DesktopUpdatesBridge } from "@noli/contracts";
import * as Option from "effect/Option";
import { Atom } from "effect/reactivity";
import { getMessages } from "gt-react";

import { flushComposerDraftStorage } from "../composerDraftStore";
import { appAtomRegistry } from "../rpc/atomRegistry";
import {
  canCheckForDesktopUpdate,
  canInstallDesktopUpdate,
  canResolveDesktopUpdateRecovery,
  dismissCompletion,
  dismissOffer,
  type DesktopUpdatesLocal,
  type DesktopUpdatesState,
  INITIAL_DESKTOP_UPDATES_STATE,
  installRefusal,
} from "./desktopUpdates.logic";

/** Absent on the web and in desktop builds that cannot update; the updates UI then renders nothing. */
export function getDesktopUpdatesBridge(): DesktopUpdatesBridge | undefined {
  return typeof window === "undefined" ? undefined : window.desktopBridge?.updates;
}

// Counts pushed views, so an answer that started before a push cannot overwrite the newer view.
let viewVersion = 0;

/**
 * The desktop's update view plus this window's requests and dismissals. The desktop pushes every
 * change, so nothing polls. Kept alive: dismissals and the draft-saving hook outlive the sidebar.
 */
export const desktopUpdatesAtom = Atom.writable(
  (get): DesktopUpdatesState => {
    const bridge = getDesktopUpdatesBridge();
    if (!bridge) return INITIAL_DESKTOP_UPDATES_STATE;
    const current = () =>
      Option.getOrElse(get.self<DesktopUpdatesState>(), () => INITIAL_DESKTOP_UPDATES_STATE);
    // Listen before reading the snapshot, so a view published in between is not lost.
    get.addFinalizer(
      bridge.onState((view) => {
        viewVersion++;
        get.setSelf({ ...current(), view });
      }),
    );
    // Registering is also the desktop's renderer-ready signal for confirming an update, so it
    // happens at app start. A failed write throws, which rejects and stops the install.
    get.addFinalizer(
      bridge.onSaveDrafts(async () => {
        flushComposerDraftStorage();
      }),
    );
    const version = viewVersion;
    bridge.getState().then(
      (view) => {
        if (version === viewVersion) get.setSelf({ ...current(), view });
      },
      () => {},
    );
    return INITIAL_DESKTOP_UPDATES_STATE;
  },
  (ctx, value: DesktopUpdatesState) => ctx.setSelf(value),
).pipe(Atom.keepAlive, Atom.withLabel("desktop:updates"));

/** Subscribes at app start and for the window's life; see the draft-saving hook above. */
export function startDesktopUpdates(): void {
  if (getDesktopUpdatesBridge()) appAtomRegistry.mount(desktopUpdatesAtom);
}

function readState(): DesktopUpdatesState {
  return appAtomRegistry.get(desktopUpdatesAtom);
}

function updateLocal(change: (local: DesktopUpdatesLocal) => DesktopUpdatesLocal): void {
  const state = readState();
  appAtomRegistry.set(desktopUpdatesAtom, { ...state, local: change(state.local) });
}

/** Stores a view an action returned, unless the desktop pushed a newer one meanwhile. */
function landView(view: DesktopUpdateView, version: number): void {
  if (version === viewVersion) appAtomRegistry.set(desktopUpdatesAtom, { ...readState(), view });
}

export async function checkForDesktopUpdate(): Promise<void> {
  const bridge = getDesktopUpdatesBridge();
  if (!bridge || !canCheckForDesktopUpdate(readState())) return;
  updateLocal((local) => ({ ...local, checking: true, error: null }));
  const version = viewVersion;
  try {
    landView(await bridge.check(), version);
  } catch (error) {
    const m = await getMessages();
    updateLocal((local) => ({
      ...local,
      error: { kind: "check", detail: thrownErrorMessage(error, m) },
    }));
  }
  updateLocal((local) => ({ ...local, checking: false }));
}

export async function installDesktopUpdate(offerId: string): Promise<void> {
  const bridge = getDesktopUpdatesBridge();
  if (!bridge || !canInstallDesktopUpdate(readState(), offerId)) return;
  updateLocal((local) => ({ ...local, pending: offerId, error: null }));
  try {
    const result = await bridge.install(offerId);
    if (!result.ok && result.code === "offer_changed") {
      // The old click cannot authorize a different release: show the new offer for a fresh click.
      if (readState().view?.offer?.id === offerId) {
        const version = viewVersion;
        try {
          landView(await bridge.getState(), version);
        } catch {
          updateLocal((local) => ({ ...local, error: { kind: "offer_changed" } }));
        }
      }
    } else {
      const refusal = installRefusal(result);
      if (refusal) updateLocal((local) => ({ ...local, error: refusal }));
    }
  } catch (error) {
    const m = await getMessages();
    updateLocal((local) => ({
      ...local,
      error: { kind: "install", detail: thrownErrorMessage(error, m) },
    }));
  }
  updateLocal((local) => ({ ...local, pending: null }));
}

export async function resolveDesktopUpdateRecovery(attemptId: string): Promise<void> {
  const bridge = getDesktopUpdatesBridge();
  if (!bridge || !canResolveDesktopUpdateRecovery(readState(), attemptId)) return;
  updateLocal((local) => ({ ...local, resolving: true, error: null }));
  const version = viewVersion;
  try {
    landView(await bridge.resolveRecovery(attemptId), version);
  } catch (error) {
    const m = await getMessages();
    updateLocal((local) => ({
      ...local,
      error: { kind: "resolve", detail: thrownErrorMessage(error, m) },
    }));
  }
  updateLocal((local) => ({ ...local, resolving: false }));
}

/** Shows the new choice at once and reverts it, with an error, if the desktop refuses it. */
export async function setDesktopUpdateAutomaticChecks(enabled: boolean): Promise<void> {
  const bridge = getDesktopUpdatesBridge();
  const state = readState();
  if (!bridge || state.view === null || state.local.automaticChecks !== null) return;
  if (state.view.automaticChecks.lockedReason !== null) return;
  updateLocal((local) => ({ ...local, automaticChecks: enabled, error: null }));
  const version = viewVersion;
  try {
    landView(await bridge.setAutomaticChecks(enabled), version);
  } catch (error) {
    const m = await getMessages();
    updateLocal((local) => ({
      ...local,
      error: { kind: "settings", detail: thrownErrorMessage(error, m) },
    }));
  }
  updateLocal((local) => ({ ...local, automaticChecks: null }));
}

export function dismissDesktopUpdateOffer(offerId: string): void {
  updateLocal((local) => dismissOffer(local, offerId));
}

export function dismissDesktopUpdateCompletion(version: string): void {
  updateLocal((local) => dismissCompletion(local, version));
}
