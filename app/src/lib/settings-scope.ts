import type { ModelCatalog, PreferenceKey, PreferenceScope, PreferenceValue, PreferencesSnapshot, Settings, SettingsPatch, StorageCleanup } from "@melonsmasher/noli-contracts";

export type ScopePatch = Omit<SettingsPatch, "omp" | "storage_cleanup"> & {
  omp?: { model_thinking?: Record<string, string | null | undefined> } | null;
  storage_cleanup?: Partial<Pick<StorageCleanup, "browser_artifacts_after_days" | "logs_after_days">> | null;
};
export interface SettingChange { path: string; label: string; value: unknown }
export interface ScopeResult { id: string; label: string; status: "saved" | "failed" | "stale" | "offline" | "incompatible"; message: string }
export const SETTING_LABELS: Record<string, string> = {
  chat_width: "Chat width",
  auto_respond_to_advisor: "Advisor feedback",
  project_base_dir: "Project folder",
  "storage_cleanup.browser_artifacts_after_days": "Browser artifact retention", "storage_cleanup.logs_after_days": "Log retention",
};

export type PreferenceField = Exclude<PreferenceKey, { field: "remote_branch" | "forge_registration" | "issue_filters" | "machine_icon" } | { repository: unknown }>["field"];
export type ScalarPreference = Extract<PreferenceValue, { field: PreferenceField }>;
export const PREFERENCE_PATHS: Record<string, PreferenceField | undefined> = {
  default_workspace: "default_workspace", submodule_policy: "submodule_policy",
  auto_settle_on_merge: "auto_settle_on_merge", auto_settle_on_close: "auto_settle_on_close",
  auto_settle_after_days: "auto_settle_after_days", refresh_interval_secs: "refresh_interval_secs",
  "storage_cleanup.worktree_on_delete": "worktree_on_delete",
  "storage_cleanup.worktree_after_days": "worktree_after_days",
  "storage_cleanup.worktree_on_merge": "worktree_on_merge",
  "storage_cleanup.worktree_unchanged": "worktree_unchanged",
  "task_dismissal.seconds": "task_dismissal",
};

/** Fleet editing shows the fleet decision, not this machine's override. */
export function preferenceSettings(current: Settings, snapshot: PreferencesSnapshot | undefined, scope: PreferenceScope): Settings {
  if (!snapshot) return current;
  const settings = { ...current, storage_cleanup: { ...current.storage_cleanup } };
  for (const entry of snapshot.entries) {
    const value = scope === "this_machine" ? entry.effective : entry.fleet?.mode === "set" ? entry.fleet.value : entry.default_value;
    switch (value.field) {
      case "default_workspace": settings.default_workspace = value.value; break;
      case "submodule_policy": settings.submodule_policy = value.value; break;
      case "auto_settle_on_merge": settings.auto_settle_on_merge = value.value; break;
      case "auto_settle_on_close": settings.auto_settle_on_close = value.value; break;
      case "auto_settle_after_days": settings.auto_settle_after_days = value.value; break;
      case "refresh_interval_secs": settings.refresh_interval_secs = value.value; break;
      case "worktree_on_delete": settings.storage_cleanup.worktree_on_delete = value.value; break;
      case "worktree_after_days": settings.storage_cleanup.worktree_after_days = value.value; break;
      case "worktree_on_merge": settings.storage_cleanup.worktree_on_merge = value.value; break;
      case "worktree_unchanged": settings.storage_cleanup.worktree_unchanged = value.value; break;
      case "task_dismissal": settings.task_dismissal = { seconds: value.value }; break;
    }
  }
  return settings;
}
const NULLABLE: Record<string, true> = { project_base_dir: true };

export function pathParts(path: string): string[] {
  // Model identifiers may contain dots: the map key is opaque, not another path.
  const prefix = "omp.model_thinking.";
  return path.startsWith(prefix) ? ["omp", "model_thinking", path.slice(prefix.length)] : path.split(".");
}
export function settingValue(settings: Settings | null | undefined, path: string): unknown {
  let value: unknown = settings;
  for (const part of pathParts(path)) {
    if (value && typeof value === "object") {
      // The source is an in-process settings object; path traversal loses its generated type.
      const fields = value as Record<string, unknown>;
      value = fields[part];
    } else value = undefined;
  }
  return value ?? null;
}
/** Shows field values that are still being saved: each path is copied on write, the rest is shared. */
export function applySettingValues(settings: Settings, values: Readonly<Record<string, unknown>>): Settings {
  const next = { ...settings } as Record<string, unknown>;
  for (const [path, value] of Object.entries(values)) {
    const parts = pathParts(path);
    let node = next;
    for (const part of parts.slice(0, -1)) {
      const child = node[part];
      node = node[part] = child && typeof child === "object" ? { ...(child as Record<string, unknown>) } : {};
    }
    node[parts.at(-1)!] = value;
  }
  return next as unknown as Settings;
}
/** The settings path each scalar preference is shown at. */
export const PREFERENCE_FIELD_PATHS = Object.fromEntries(Object.entries(PREFERENCE_PATHS).map(([path, field]) => [field, path])) as Record<PreferenceField, string>;
export function patchChanges(patch: ScopePatch): SettingChange[] {
  const changes: SettingChange[] = [];
  const add = (path: string, value: unknown) => changes.push({ path, value, label: SETTING_LABELS[path] ?? (path.startsWith("omp.model_thinking.") ? `Noli-only effort · ${path.slice(19)}` : path) });
  for (const [key, value] of Object.entries(patch)) {
    if (value === undefined || value === null) continue;
    if (key === "omp" || key === "storage_cleanup") {
      for (const [field, nested] of Object.entries(value as object)) {
        if (field === "model_thinking" && nested) for (const [model, level] of Object.entries(nested)) { if (level !== undefined) add(`omp.model_thinking.${model}`, level); }
        else add(`${key}.${field}`, nested);
      }
    } else {
      const decoded = NULLABLE[key] ? value === "clear" ? null : typeof value === "object" && value !== null && "set" in value ? value.set : value : value;
      add(key, decoded);
    }
  }
  return changes;
}

/** Build each replacement object from its owning machine, never the display representative. */
export function materializePatch(current: Settings, changes: readonly SettingChange[]): SettingsPatch {
  const patch: Record<string, unknown> = {};
  for (const { path, value } of changes) {
    const parts = pathParts(path);
    if (parts.length === 1) patch[path] = NULLABLE[path] ? value === null ? "clear" : { set: value } : value;
    else {
      const group = parts[0] as "omp" | "storage_cleanup";
      const nested = (patch[group] ??= group === "storage_cleanup"
        ? { browser_artifacts_after_days: current.storage_cleanup?.browser_artifacts_after_days ?? null, logs_after_days: current.storage_cleanup?.logs_after_days ?? null }
        : { ...current.omp }) as Record<string, unknown>;
      if (parts.length === 3) {
        const map = (nested.model_thinking = { ...(nested.model_thinking as object) }) as Record<string, unknown>;
        if (value === null) delete map[parts[2]!];
        else map[parts[2]!] = value;
      } else nested[parts[1]!] = value;
    }
  }
  return patch as SettingsPatch;
}
export function formatSettingValue(value: unknown): string {
  if (value == null || value === "") return "Default / off";
  if (typeof value === "boolean") return value ? "On" : "Off";
  if (typeof value === "object") return "Configured";
  return String(value).replaceAll("_", " ");
}

/** Fanout applies Noli UI preferences to connected machines, never durable Mesh Global state. */
export function fleetChangeAllowed(change: SettingChange): boolean {
  return (Object.hasOwn(SETTING_LABELS, change.path) && change.path !== "project_base_dir") || change.path.startsWith("omp.model_thinking.");
}
/** Native catalogs are keyed by persistence identity, which differs between machines. */
export function activeCatalog(settings: Settings | null | undefined, catalogs: Record<string, ModelCatalog | undefined>): ModelCatalog | undefined {
  return settings?.omp ? catalogs[settings.omp.default_profile ?? "default"] : undefined;
}

/** Fleet pickers share model identities and supported effort, not environment identities. */
export function commonModels(catalogs: readonly (ModelCatalog | undefined)[]): ModelCatalog["models"] {
  const models = catalogs[0]?.models ?? [];
  return models.filter(model => catalogs.every(catalog => catalog?.models.some(candidate => candidate.id === model.id)))
    .map(model => ({ ...model, thinking_levels: model.thinking_levels.filter(level => catalogs.every(catalog => catalog?.models.find(candidate => candidate.id === model.id)?.thinking_levels.includes(level))) }));
}
export function incompatibility(current: Settings, catalogs: Record<string, ModelCatalog | undefined>, changes: readonly SettingChange[]): string | null {
  const catalog = activeCatalog(current, catalogs);
  for (const change of changes.filter(change => change.path.startsWith("omp.model_thinking.") && change.value != null)) {
    const id = pathParts(change.path)[2];
    const model = catalog?.models.find(model => model.id === id);
    if (!model || change.value !== "auto" && !model.thinking_levels.includes(String(change.value))) return `The requested effort for ${id} is not available on this machine.`;
  }
  return null;
}

export interface FleetTarget { id: string; label: string; connected: boolean; settings: Settings | null; catalogs: Record<string, ModelCatalog | undefined> }
export async function saveFleet(targets: readonly FleetTarget[], changes: readonly SettingChange[], save: (id: string, patch: SettingsPatch) => Promise<"ok" | "stale" | "failed">): Promise<ScopeResult[]> {
  return Promise.all(targets.map(async target => {
    const result = (status: ScopeResult["status"], message: string): ScopeResult => ({ id: target.id, label: target.label, status, message });
    if (!target.connected) return result("offline", "Skipped — offline. No change is queued.");
    if (!target.settings) return result("failed", "Settings have not loaded. Nothing was saved.");
    const reason = incompatibility(target.settings, target.catalogs, changes);
    if (reason) return result("incompatible", reason);
    try {
      const outcome = await save(target.id, materializePatch(target.settings, changes));
      return outcome === "ok" ? result("saved", "Changes saved.") : result(outcome, outcome === "stale" ? "Settings changed elsewhere. Review current values before applying again." : "Could not save. Review this machine and try again.");
    } catch { return result("failed", "Could not save. Review this machine and try again."); }
  }));
}
