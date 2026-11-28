import type { IconName } from "@melonsmasher/noli-presentation/brand";

export type SettingsSection = "general" | "appearance" | "dictation" | "machines" | "mesh" | "models" | "provider_accounts" | "providers" | "skills" | "source_control" | "tasks" | "storage" | "diagnostics" | "archived";

type SectionInfo = { id: SettingsSection; label: string; icon: IconName };

export const SETTINGS_NAV_GROUPS: { label: string; sections: SectionInfo[] }[] = [
  { label: "Preferences", sections: [
    { id: "general", label: "General", icon: "gear" },
    { id: "appearance", label: "Appearance", icon: "palette" },
    { id: "dictation", label: "Dictation", icon: "chat" },
  ] },
  { label: "Agents", sections: [
    { id: "provider_accounts", label: "Providers", icon: "layers" },
    { id: "models", label: "Model routing", icon: "brain" },
    { id: "providers", label: "Agent runtime", icon: "pi" },
    { id: "skills", label: "Skills", icon: "book-open" },
  ] },
  { label: "Work", sections: [
    { id: "source_control", label: "Source control", icon: "branch" },
    { id: "tasks", label: "Tasks", icon: "check" },
  ] },
  { label: "Fleet", sections: [
    { id: "machines", label: "Machines", icon: "server" },
    { id: "mesh", label: "Mesh", icon: "network" },
  ] },
  { label: "Data", sections: [
    { id: "storage", label: "Storage", icon: "hard-drive" },
    { id: "archived", label: "Archived threads", icon: "archive" },
    { id: "diagnostics", label: "Diagnostics", icon: "clock" },
  ] },
];

export const SETTINGS_SECTIONS: SectionInfo[] = SETTINGS_NAV_GROUPS.flatMap(group => group.sections);

/** Entirely device-local sections state no machine scope; mixed sections mark their local groups. */
export const APP_SECTIONS: Record<SettingsSection, boolean> = {
  general: false, appearance: false, dictation: true, machines: true, mesh: true, models: false,
  provider_accounts: false, providers: false, skills: false, source_control: false, tasks: false, storage: false, diagnostics: false, archived: false,
};

export type ScopeSentence = { lead: string; picker: boolean; mode: "read" | "defaults" | "bulk"; machineOnly: boolean };

/**
 * The sentence above a machine-scoped page, with the machine picker as its object
 * ("Editing settings on This Mac"). Device-only pages return null and say nothing about scope.
 * Diagnostics from this device's client name no machine: the picker does not apply to them.
 * Agent runtime owns its named-machine selector inline, separate from portable native saves.
 */
export function scopeSentence(section: SettingsSection, fleet: boolean, diagnosticsSource: "server" | "client" = "server"): ScopeSentence | null {
  if (APP_SECTIONS[section] || section === "providers") return null;
  if (section === "diagnostics") return diagnosticsSource === "client"
    ? { lead: "From this device", picker: false, mode: "read", machineOnly: true }
    : { lead: "View diagnostics for", picker: true, mode: "read", machineOnly: true };
  if (section === "provider_accounts") return { lead: "View accounts for", picker: true, mode: "read", machineOnly: false };
  if (section === "skills") return { lead: "Manage skills on", picker: true, mode: "read", machineOnly: true };
  if (section === "archived") return { lead: "View archived threads for", picker: true, mode: "read", machineOnly: false };
  if (section === "models" || section === "source_control" || section === "tasks") return { lead: "Applies to", picker: true, mode: "defaults", machineOnly: false };
  return { lead: fleet ? "Save to each connected machine" : "Save to", picker: true, mode: "bulk", machineOnly: false };
}

/** Server publications already include forge accounts; count shared accounts once, without extra reads. */
export function forgeSignInCount(connections: readonly { origin: { id: string }; accounts: readonly { id: string; state: string }[] }[]): number {
  const needingSignIn = new Set<string>();
  for (const connection of connections) for (const account of connection.accounts) {
    if (account.state === "needs_sign_in") needingSignIn.add(JSON.stringify([connection.origin.id, account.id]));
  }
  return needingSignIn.size;
}
