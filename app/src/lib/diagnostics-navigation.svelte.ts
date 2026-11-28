import { settingsScope } from "./settings-scope.svelte";
import { store } from "./store.svelte";

/** `source` is shared with Settings so the scope sentence names the report actually shown. */
export const diagnosticsNavigation = $state<{ focus: { machineId: string; threadId: string } | null; source: "server" | "client" }>({ focus: null, source: "server" });

export function openDiagnostics(machineId: string, threadId: string): void {
  if (!settingsScope.select(machineId)) return;
  diagnosticsNavigation.focus = { machineId, threadId };
  store.settingsSection = "diagnostics";
  store.view = "settings";
}
