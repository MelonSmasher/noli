import { tick } from "svelte";
import { store, THIS_DEVICE } from "./store.svelte";
import type { ModelCatalog, PreferenceChange, PreferenceScope, Settings } from "@melonsmasher/noli-contracts";
import { activeCatalog, applySettingValues, commonModels, fleetChangeAllowed, formatSettingValue, materializePatch, patchChanges, preferenceSettings, PREFERENCE_FIELD_PATHS, PREFERENCE_PATHS, saveFleet, settingValue, type PreferenceField, type ScalarPreference, type ScopePatch, type ScopeResult } from "./settings-scope";
export type { ScopePatch } from "./settings-scope";

export class SettingsScope {
  target = $state(THIS_DEVICE);
  /** Scope-wide exclusive work (tool-report consent). Field saves never set it; see `saving`. */
  #exclusive = $state(false);
  /** Values shown before their save is answered, by settings path. */
  #pending = $state<Record<string, { id: number; value: unknown }>>({});
  #inFlight = $state(0);
  #nextSave = 0;
  #queue: Promise<unknown> = Promise.resolve();
  /** Machine selections; a reply for an earlier selection is obsolete. */
  #selection = 0;
  /** Any save or exclusive work in flight: the machine choice waits for it. */
  get busy() { return this.#exclusive || this.#inFlight > 0; }
  set busy(value: boolean) { this.#exclusive = value; }
  /** Bumped to resynchronize field editors with settled values; never a remount key. */
  version = $state(0);
  error = $state("");
  results = $state<ScopeResult[]>([]);
  constructor(private readonly storageKey: string, initial: string) { this.target = initial; }
  get fleet() { return this.target === "all"; }
  get ids() { return this.fleet ? store.machines.map(view => view.machine.id) : store.machine(this.target) ? [this.target] : []; }
  get connectedIds() { return this.ids.filter(id => store.isConnected(id)); }
  get offlineIds() { return this.ids.filter(id => !store.isConnected(id)); }
  get machineId() { return this.fleet ? this.connectedIds.find(id => id === THIS_DEVICE) ?? this.connectedIds[0] ?? THIS_DEVICE : this.target; }
  get preferenceContext() { return store.view === "settings" && ["source_control", "tasks"].includes(store.settingsSection); }
  get label() { return this.fleet ? this.preferenceContext ? "Fleet" : "All machines" : store.machine(this.target) ? store.machineLabel(this.target) : "Unavailable machine"; }
  get preferenceScope(): PreferenceScope { return this.fleet ? "fleet" : "this_machine"; }
  get preferences() { return store.preferences[this.machineId]; }
  get preferencesStatus() { return store.preferencesStatus[this.machineId]; }
  get preferencesReady() { return store.preferencesCurrent(this.machineId) && !!store.settings[this.machineId] && (!this.fleet || !!this.preferences?.sync.group_id); }
  /** The selected machine's settings, with values still being saved shown in place. */
  get settings(): Settings | null {
    const current = store.settings[this.machineId];
    const settings = current ? this.preferenceContext ? preferenceSettings(current, this.preferences, this.preferenceScope) : current : null;
    const pending = Object.entries(this.#pending);
    return settings && pending.length ? applySettingValues(settings, Object.fromEntries(pending.map(([path, { value }]) => [path, value]))) : settings;
  }
  preference(field: PreferenceField) { return this.preferences?.entries.find(entry => entry.key.field === field); }
  get ready() { return this.connectedIds.length > 0 && this.connectedIds.every(id => !!store.settings[id]); }
  get catalogs(): Record<string, ModelCatalog | undefined> { return store.servers[this.machineId]?.info?.model_catalogs ?? {}; }
  models() {
    const catalogs = (this.fleet ? this.connectedIds : [this.machineId]).map(id => activeCatalog(store.settings[id], store.servers[id]?.info?.model_catalogs ?? {}));
    return this.fleet ? commonModels(catalogs) : catalogs[0]?.models ?? [];
  }
  init() {
    try { const value = localStorage.getItem(this.storageKey); if (value) this.target = value; } catch { /* Scope remains session-local when storage is unavailable. */ }
  }
  watch() {
    const stops = this.connectedIds.map(id => store.watchSettings(id));
    if (this.preferenceContext && store.isConnected(this.machineId)) stops.push(store.watchPreferences(this.machineId));
    return () => { for (const stop of stops) stop(); };
  }
  select(id: string) {
    if (this.busy) return false;
    this.target = id;
    this.results = [];
    this.error = "";
    this.#selection += 1;
    this.version += 1;
    try { localStorage.setItem(this.storageKey, id); } catch { /* In-session choice still works. */ }
    return true;
  }
  values(path: string) {
    return this.ids.map(id => ({ id, label: store.machineLabel(id), value: store.isConnected(id) && store.settings[id] ? settingValue(store.settings[id], path) : undefined }));
  }
  mixed(path: string) {
    if (PREFERENCE_PATHS[path] || this.saving(path)) return false;
    if (!this.fleet) return false;
    const values = this.connectedIds.filter(id => !!store.settings[id]).map(id => settingValue(store.settings[id], path));
    return values.length > 1 && values.some(value => JSON.stringify(value) !== JSON.stringify(values[0]));
  }
  /** A field whose save is in flight; only that field waits, the rest of the scope stays editable. */
  saving(path: string) { return Object.hasOwn(this.#pending, path); }
  /** Rewrites one field's editor from its current value (after invalid input), leaving every other field as typed. */
  reset(path: string) { this.#resets[path] = (this.#resets[path] ?? 0) + 1; }
  resets(path: string) { return this.#resets[path] ?? 0; }
  #resets = $state<Record<string, number>>({});
  async setPreference(value: ScalarPreference, context = "Preferences"): Promise<boolean | null> {
    return this.changePreference(value.field, { mode: "set", value }, this.preferenceScope, context);
  }
  async changePreference(field: PreferenceField, change: PreferenceChange, scope: PreferenceScope = this.preferenceScope, context = "Preferences"): Promise<boolean | null> {
    if (this.#exclusive || !this.preferencesReady) return false;
    const machineId = this.machineId;
    const target = this.target;
    const selection = this.#selection;
    const view = store.view;
    const section = store.settingsSection;
    const current = () => this.target === target && this.machineId === machineId && this.#selection === selection
      && store.view === view && store.settingsSection === section;
    // Show the value the field will have, at the scope on screen: set, reset to default, or inherit the fleet.
    const entry = this.preference(field);
    const value = change.mode === "set" ? (change.value as ScalarPreference).value
      : change.mode === "default" || entry?.fleet?.mode !== "set" ? entry?.default_value.value : entry.fleet.value.value;
    const shown = scope === this.preferenceScope && (change.mode === "set" || entry) ? [[PREFERENCE_FIELD_PATHS[field], value] as const] : [];
    return this.#save(shown, async () => {
      this.error = "";
      this.results = [];
      const outcome = await store.applyPreferences(machineId, scope, [{ key: { field }, change }], context, current);
      if (outcome === null) return null;
      const message = outcome === "ok"
        ? scope === "fleet" ? "Saved for all machines." : "Saved on this machine."
        : "Couldn't finish saving. Check the connection and try again.";
      this.results = [{ id: machineId, label: scope === "fleet" ? "Fleet" : store.machineLabel(machineId), status: outcome === "ok" ? "saved" : outcome, message }];
      if (outcome !== "ok") this.error = message;
      return outcome === "ok";
    });
  }
  async update(patch: ScopePatch, context = "Settings"): Promise<boolean> {
    if (this.#exclusive || !this.ready) return false;
    const target = this.target;
    const changes = patchChanges(patch);
    if (this.fleet && changes.some(change => !fleetChangeAllowed(change))) {
      this.error = "Choose a specific machine to change credentials or machine-local configuration.";
      this.version += 1;
      return false;
    }
    const fleet = this.fleet;
    const saved = await this.#save(changes.map(change => [change.path, change.value] as const), async () => {
      this.error = "";
      this.results = [];
      if (!fleet) {
        // Read at dispatch: an earlier queued save has advanced the revision by now.
        const current = store.settings[target];
        if (!current || !store.isConnected(target)) return false;
        const outcome = await store.patchSettings(target, materializePatch(current, changes), context);
        this.results = [{ id: target, label: store.machineLabel(target), status: outcome === "ok" ? "saved" : outcome, message: outcome === "ok" ? "Changes saved." : outcome === "stale" ? "Settings changed elsewhere. Review the latest values and try again." : "Could not save. Your change was not applied." }];
      } else {
        // Capture identity and settings at dispatch. Reconnecting machines are never queued or adopted mid-save.
        const targets = this.ids.map(id => ({ id, label: store.machineLabel(id), connected: store.isConnected(id), settings: store.settings[id] ?? null, catalogs: store.servers[id]?.info?.model_catalogs ?? {} }));
        this.results = await saveFleet(targets, changes, (id, next) => store.isConnected(id) ? store.patchSettings(id, next, context) : Promise.resolve("failed"));
      }
      const failed = this.results.filter(result => !["saved", "offline"].includes(result.status));
      if (failed.length) this.error = `${failed.map(result => result.label).join(", ")}: ${failed[0]!.message}`;
      return failed.length === 0 && this.results.some(result => result.status === "saved");
    });
    return saved === true;
  }
  /**
   * Shows `values` at once and sends `run` after earlier saves of this scope
   * (each needs the revision the previous one produced). The UI never waits:
   * only the fields being saved report `saving`. When the save settles the
   * shown values give way to the server's (saved, or unchanged on failure,
   * with the error in `error`/`results` and a toast from the store).
   */
  #save(values: readonly (readonly [string, unknown])[], run: () => Promise<boolean | null>): Promise<boolean | null> {
    const id = ++this.#nextSave;
    for (const [path, value] of values) this.#pending[path] = { id, value };
    // Idle: dispatch now, capturing ownership at the click. Otherwise after the previous save settles.
    const result = this.#inFlight === 0 ? run() : this.#queue.then(run);
    this.#inFlight += 1;
    this.#queue = result.catch(() => {});
    return result.then(outcome => {
      // Resynchronize field editors with the authoritative value, except for an obsolete reply.
      if (outcome !== null) this.version += 1;
      return outcome;
    }).finally(() => {
      for (const [path] of values) if (this.#pending[path]?.id === id) delete this.#pending[path];
      this.#inFlight -= 1;
    });
  }
}
export const settingsScope = new SettingsScope("noli.settings.target", THIS_DEVICE);

/**
 * Mixed controls never pretend the representative is a unanimous fleet value.
 * The editor is rewritten only when this field's own shown value changes (its
 * save settles or reverts, another machine changes it, the target changes) or
 * it is reset; another field's save never touches text typed here.
 */
export function scopeField(node: HTMLInputElement | HTMLSelectElement, initialPath: string) {
  let path = $state(initialPath);
  let mixedOption: HTMLOptionElement | null = null;
  let generation = 0;
  let applied: string | null = null;
  const placeholder = node instanceof HTMLInputElement ? node.placeholder : "";
  const stop = $effect.root(() => {
    $effect(() => {
      const mixed = settingsScope.mixed(path);
      const value = settingValue(settingsScope.settings, path);
      const shown = JSON.stringify([settingsScope.target, path, settingsScope.resets(path), mixed, value]);
      if (shown === applied) return;
      applied = shown;
      if (node instanceof HTMLSelectElement) {
        if (mixed && !mixedOption) {
          mixedOption = new Option("Mixed across machines", "__noli_mixed__");
          mixedOption.disabled = true;
          node.prepend(mixedOption);
        } else if (!mixed && mixedOption) { mixedOption.remove(); mixedOption = null; }
        const selected = mixed ? "__noli_mixed__" : String(value ?? "");
        node.value = selected;
        const current = ++generation;
        // Svelte's select value binding runs after actions on mount; restore scope state after that flush.
        void tick().then(() => { if (current === generation) node.value = selected; });
      } else if (node.type === "checkbox") {
        node.checked = path.endsWith("_after_days") ? value != null : Boolean(value);
        node.indeterminate = mixed;
        node.setAttribute("aria-checked", mixed ? "mixed" : String(node.checked));
      } else {
        node.value = mixed ? "" : String(value ?? "");
        node.placeholder = mixed ? "Mixed" : placeholder;
      }
      node.dataset.mixed = String(mixed);
      node.title = mixed ? "Different values on selected machines. Changing this applies to connected machines." : "";
    });
  });
  return { update(next: string) { path = next; }, destroy() { generation += 1; stop(); mixedOption?.remove(); } };
}
export { formatSettingValue };
