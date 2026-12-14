import { DesktopUpdateInstallResult, DesktopUpdateView } from "@noli/contracts";
import * as Effect from "effect/Effect";
import * as Schema from "effect/Schema";

import * as DesktopUpdates from "../../updates/DesktopUpdates.ts";
import * as IpcChannels from "../channels.ts";
import { makeIpcMethod } from "../DesktopIpc.ts";

export const getUpdateState = makeIpcMethod({
  channel: IpcChannels.UPDATES_GET_STATE_CHANNEL,
  payload: Schema.Void,
  result: DesktopUpdateView,
  handler: Effect.fn("desktop.ipc.updates.getState")(function* () {
    return yield* (yield* DesktopUpdates.DesktopUpdates).getState;
  }),
});

export const checkForUpdate = makeIpcMethod({
  channel: IpcChannels.UPDATES_CHECK_CHANNEL,
  payload: Schema.Void,
  result: DesktopUpdateView,
  handler: Effect.fn("desktop.ipc.updates.check")(function* () {
    return yield* (yield* DesktopUpdates.DesktopUpdates).check;
  }),
});

export const installUpdate = makeIpcMethod({
  channel: IpcChannels.UPDATES_INSTALL_CHANNEL,
  payload: Schema.String,
  result: DesktopUpdateInstallResult,
  handler: Effect.fn("desktop.ipc.updates.install")(function* (offerId) {
    return yield* (yield* DesktopUpdates.DesktopUpdates).install(offerId);
  }),
});

export const resolveUpdateRecovery = makeIpcMethod({
  channel: IpcChannels.UPDATES_RESOLVE_RECOVERY_CHANNEL,
  payload: Schema.String,
  result: DesktopUpdateView,
  handler: Effect.fn("desktop.ipc.updates.resolveRecovery")(function* (attemptId) {
    return yield* (yield* DesktopUpdates.DesktopUpdates).resolveRecovery(attemptId);
  }),
});

export const setUpdateDraftsReady = makeIpcMethod({
  channel: IpcChannels.UPDATES_DRAFTS_READY_CHANNEL,
  payload: Schema.Boolean,
  result: Schema.Void,
  handler: Effect.fn("desktop.ipc.updates.setDraftsReady")(function* (ready) {
    yield* (yield* DesktopUpdates.DesktopUpdates).setRendererReady(ready);
  }),
});

export const updateDraftsSaved = makeIpcMethod({
  channel: IpcChannels.UPDATES_DRAFTS_SAVED_CHANNEL,
  payload: Schema.Struct({ requestId: Schema.String, ok: Schema.Boolean }),
  result: Schema.Void,
  handler: Effect.fn("desktop.ipc.updates.draftsSaved")(function* ({ requestId, ok }) {
    yield* (yield* DesktopUpdates.DesktopUpdates).draftsSaved(requestId, ok);
  }),
});

export const setAutomaticUpdateChecks = makeIpcMethod({
  channel: IpcChannels.UPDATES_SET_AUTOMATIC_CHECKS_CHANNEL,
  payload: Schema.Boolean,
  result: DesktopUpdateView,
  handler: Effect.fn("desktop.ipc.updates.setAutomaticChecks")(function* (enabled) {
    return yield* (yield* DesktopUpdates.DesktopUpdates).setAutomaticChecks(enabled);
  }),
});

export const methods = [
  getUpdateState,
  checkForUpdate,
  installUpdate,
  resolveUpdateRecovery,
  setUpdateDraftsReady,
  updateDraftsSaved,
  setAutomaticUpdateChecks,
] as const;
