import type { SettingsSection } from "./settings-sections";
import { SettingsScope } from "./settings-scope.svelte";
import { store } from "./store.svelte";

export type RouteRepair = { target: string; role: string; account: string; previousFilter: string };
export const settingsNavigation = $state<{ target: { section: SettingsSection; id: string } | null }>({ target: null });
export const providerSettingsScope = new SettingsScope("noli.settings.accounts-view", "all");

export function openSetting(section: SettingsSection, id: string) {
  settingsNavigation.target = { section, id };
  store.settingsSection = section;
  store.view = "settings";
}
