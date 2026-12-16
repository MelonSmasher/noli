import type { DesktopUpdatesBridge, DesktopUpdateView } from "@noli/contracts";
import type { IpcRenderer, IpcRendererEvent } from "electron";

import * as IpcChannels from "../ipc/channels.ts";

/** `desktopBridge.updates`, built in the preload. */
export function makeUpdatesBridge(ipcRenderer: IpcRenderer): DesktopUpdatesBridge {
  let saveDrafts: (() => Promise<void>) | null = null;
  ipcRenderer.on(IpcChannels.UPDATES_SAVE_DRAFTS_CHANNEL, (_event, requestId: unknown) => {
    if (typeof requestId !== "string") return;
    const listener = saveDrafts;
    const saved =
      listener === null
        ? Promise.resolve(false)
        : listener().then(
            () => true,
            () => false,
          );
    void saved.then((ok) =>
      ipcRenderer.invoke(IpcChannels.UPDATES_DRAFTS_SAVED_CHANNEL, { requestId, ok }),
    );
  });
  return {
    getState: () => ipcRenderer.invoke(IpcChannels.UPDATES_GET_STATE_CHANNEL),
    check: () => ipcRenderer.invoke(IpcChannels.UPDATES_CHECK_CHANNEL),
    install: (offerId) => ipcRenderer.invoke(IpcChannels.UPDATES_INSTALL_CHANNEL, offerId),
    resolveRecovery: (attemptId) =>
      ipcRenderer.invoke(IpcChannels.UPDATES_RESOLVE_RECOVERY_CHANNEL, attemptId),
    onState: (listener) => {
      const wrapped = (_event: IpcRendererEvent, view: DesktopUpdateView) => listener(view);
      ipcRenderer.on(IpcChannels.UPDATES_STATE_CHANNEL, wrapped);
      return () => ipcRenderer.removeListener(IpcChannels.UPDATES_STATE_CHANNEL, wrapped);
    },
    setAutomaticChecks: (enabled) =>
      ipcRenderer.invoke(IpcChannels.UPDATES_SET_AUTOMATIC_CHECKS_CHANNEL, enabled),
    // Registering the saver is also the window's ready signal for confirming an update.
    onSaveDrafts: (listener) => {
      saveDrafts = listener;
      void ipcRenderer.invoke(IpcChannels.UPDATES_DRAFTS_READY_CHANNEL, true);
      return () => {
        if (saveDrafts !== listener) return;
        saveDrafts = null;
        void ipcRenderer.invoke(IpcChannels.UPDATES_DRAFTS_READY_CHANNEL, false);
      };
    },
  };
}
