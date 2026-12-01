import type { ApprovalMode, NativeSetting, NativeSettingChange, NativeResourceKind } from "@melonsmasher/noli-contracts";

export type ConcreteApprovalMode = Exclude<ApprovalMode, "agent_default">;

/** OMP's native names are distinct from Noli's persisted thread choices. */
export function nativeApprovalMode(value: unknown): ConcreteApprovalMode | null {
  switch (value) {
    case "always-ask": return "always_ask";
    case "write": return "writes_only";
    case "yolo": return "never";
    default: return null;
  }
}

/** Inheritance stays persisted; pickers resolve it to the machine's mode for display and never offer it. */
export function resolveApprovalMode(
  choice: ApprovalMode | null | undefined,
  setting: NativeSetting | null | undefined,
  reportedMode?: unknown,
): ConcreteApprovalMode | null {
  const live = nativeApprovalMode(reportedMode);
  if (live) return live;
  if (choice && choice !== "agent_default") return choice;
  if (!setting || setting.sensitive) return null;
  return nativeApprovalMode(setting.value ?? setting.default);
}

export const NATIVE_PAGES = [
  { id: "behavior", label: "Behavior", description: "How your agent reasons, plans and maintains its context." },
  { id: "tools", label: "Tools & services", description: "Search, read the web and configure your agent’s tools." },
  { id: "knowledge", label: "Memory", description: "Choose what your agent remembers and where it is stored." },
  { id: "plugins", label: "Plugins", description: "Manage extensions for this machine’s Oh My Pi environment." },
  { id: "runtime", label: "Runtime", description: "This machine’s dedicated Oh My Pi installation." },
  { id: "advanced", label: "Advanced", description: "Search native settings, tools and integrations." },
] as const;
export type NativePage = typeof NATIVE_PAGES[number]["id"];

/** These preferences live alongside gateway models, never in a second OMP Models page. */
export function isModelSetting(setting: NativeSetting): boolean {
  if (setting.key === "modelRoles.web") return false;
  return setting.category === "models" || /^(model|defaultmodel|defaultthinking|thinking|sampling|temperature|minp$|servicetier$|top[p_k]|cycleorder|includemodelinprompt|enabledmodels|disabledproviders|retry(?:\.|$))/i.test(setting.key);
}
/** Direct model-provider credentials and routing are managed exclusively by the gateway. */
export function isGatewayManagedSetting(setting: NativeSetting): boolean {
  if (setting.key === "modelRoles.web") return false;
  return /^(defaultmodel$|defaultthinking(?:level)?$|modelroles(?:\.|$)|enabledmodels$|disabledproviders$|modelproviderorder$|enabledproviders$|providers(?:\.|$)|credentials?(?:\.|$)|auth(?:\.|$)|broker(?:\.|$)|gateway(?:\.|$))/i.test(setting.key) && setting.key !== "providers.fetch";
}
export function settingPage(setting: NativeSetting): NativePage {
  if (setting.key === "providers.fetch" || setting.key === "modelRoles.web") return "tools";
  if (isModelSetting(setting) || isGatewayManagedSetting(setting)) return "advanced";
  if (setting.category === "knowledge" || setting.category === "tools" || setting.category === "runtime") return setting.category;
  return "behavior";
}
export function filterSettings(settings: NativeSetting[], page: NativePage, search: string, advanced: boolean): NativeSetting[] {
  const query = search.trim().toLowerCase();
  return settings.filter(setting => {
    if (isModelSetting(setting) || isGatewayManagedSetting(setting)) return false;
    if (page !== "advanced" && settingPage(setting) !== page) return false;
    const value = setting.value ?? setting.default;
    const readableList = setting.value_type === "array" && Array.isArray(value) && value.every(item => typeof item === "string");
    if (page !== "advanced" && !advanced && (!setting.common || ["object", "record"].includes(setting.value_type) || (setting.value_type === "array" && !readableList))) return false;
    return !query || `${setting.label} ${setting.key} ${setting.description}`.toLowerCase().includes(query);
  });
}
export const PAGE_RESOURCES: Record<NativePage, NativeResourceKind[]> = {
  behavior: ["watchdog"],
  tools: ["mcp", "lsp", "dap", "hooks", "tools", "extensions", "plugins", "marketplaces"],
  knowledge: ["agents", "skills", "rules", "commands", "prompts", "context"],
  plugins: [], runtime: ["themes", "keybindings", "environment"], advanced: [],
};
/** Global editors must never start from a machine or project override. */
export function settingValue(setting: NativeSetting, global = false): unknown {
  if (setting.sensitive) return undefined;
  return (global ? setting.global : setting.value) ?? setting.default;
}
export function inputValue(setting: NativeSetting, global = false): string {
  const value = settingValue(setting, global);
  if (value === undefined || value === null) return "";
  return typeof value === "string" ? value : JSON.stringify(value, null, 2);
}
export function supportsSetting(setting: NativeSetting): boolean {
  return ["string", "enum", "number", "boolean", "object", "record", "array"].includes(setting.value_type);
}
/**
 * Confirms a machine save from the server's reply and returns the value it takes effect with.
 * An accepted save stays `pending` while the machine applies it in the background; until then
 * the effective value is the previous one, so the submitted machine value stands in for it
 * unless another layer overrides it.
 */
export function confirmMachineSave(setting: NativeSetting | undefined, change: NativeSettingChange): unknown {
  if (!setting || setting.error || setting.status === "drift" || setting.status === "incompatible") throw new Error(setting?.error || "The setting was not applied; refresh to inspect its status.");
  const pending = setting.status === "pending";
  if (change.op === "set" && !setting.sensitive && JSON.stringify((pending ? setting.machine : setting.saved) ?? setting.default) !== JSON.stringify(change.value)) throw new Error("The requested value was not persisted.");
  return pending && setting.source === "machine" ? setting.machine : setting.value;
}
/** Mirror native executable classification for local confirmation; the server remains authoritative. */
export function requiresSettingTrust(key: string, value: unknown): boolean {
  if (["extensions", "hooks", "plugins", "mcp"].includes(key.split(".")[0] ?? "")) return true;
  if (key.split(/[^a-zA-Z0-9]+/).some(token => {
    const normalized = token.toLowerCase();
    return ["command", "args", "executable", "binary", "code"].includes(normalized) || normalized.endsWith("command") || normalized.endsWith("executable");
  })) return true;
  if (Array.isArray(value)) return value.some(item => requiresSettingTrust("item", item));
  if (value && typeof value === "object") return Object.entries(value).some(([key, value]) => requiresSettingTrust(key, value));
  return typeof value === "string" && value.startsWith("!");
}
export function parseSetting(setting: NativeSetting, text: string): unknown {
  if (!supportsSetting(setting)) throw new Error("This setting is unsupported by the installed runtime.");
  if (setting.value_type === "string") return text;
  if (setting.value_type === "enum") {
    if (!setting.choices.includes(text)) throw new Error("Choose a supported value.");
    return text;
  }
  if (setting.value_type === "number") {
    if (!text.trim() || !Number.isFinite(Number(text))) throw new Error("Enter a finite number.");
    return Number(text);
  }
  if (setting.value_type === "boolean") {
    if (text !== "true" && text !== "false") throw new Error("Choose true or false.");
    return text === "true";
  }
  const value: unknown = JSON.parse(text);
  if (setting.value_type === "array" && !Array.isArray(value)) throw new Error("Enter a JSON array.");
  if (["object", "record"].includes(setting.value_type) && (!value || typeof value !== "object" || Array.isArray(value))) throw new Error("Enter a JSON object.");
  return value;
}
