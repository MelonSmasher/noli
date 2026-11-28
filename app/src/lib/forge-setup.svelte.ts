import { store } from "./store.svelte";
import { settingsScope } from "./settings-scope.svelte";
import type { ForgeKind } from "@melonsmasher/noli-contracts";

/** What the add-account flow should start with; null fields let the user choose. */
export type ForgeSetupRequest = { host: string | null; provider: ForgeKind | null };

/**
 * Opens Noli Forge settings with the add-account flow from anywhere in the app,
 * for example from Tasks when a repository's host has no account. Settings own
 * the flow; this only carries the request across views.
 */
class ForgeSetup {
  request = $state<ForgeSetupRequest | null>(null);

  /**
   * Keeps a Fleet settings scope, so the new credential is shared with every
   * machine. With a single machine selected, `machineId` switches to that machine.
   */
  open(target: { host?: string | null; provider?: ForgeKind | null; machineId?: string } = {}): boolean {
    if (target.machineId && !settingsScope.fleet && settingsScope.target !== target.machineId && !settingsScope.select(target.machineId)) return false;
    this.request = { host: target.host ?? null, provider: target.provider ?? null };
    store.settingsSection = "source_control";
    store.view = "settings";
    return true;
  }

  /** Consumes the pending request once; the add-account dialog calls this when it opens. */
  take(): ForgeSetupRequest | null {
    const value = this.request;
    this.request = null;
    return value;
  }
}

export const forgeSetup = new ForgeSetup();
