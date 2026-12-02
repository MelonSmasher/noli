import type { SettingsSection } from "./settings-sections";
import { SettingsScope } from "./settings-scope.svelte";
import { store } from "./store.svelte";

export type RouteRepair = { target: string; role: string; account: string; previousFilter: string };
export const settingsNavigation = $state<{ target: { section: SettingsSection; id: string } | null }>({ target: null });
export const providerSettingsScope = new SettingsScope("noli.settings.accounts-view", "all");
/** Routing rules target ("all" or a machine id) the next Providers navigation selects. */
export const providerRulesRequest = $state<{ target: string | null }>({ target: null });

export function openSetting(section: SettingsSection, id: string) {
  settingsNavigation.target = { section, id };
  store.settingsSection = section;
  store.view = "settings";
}
