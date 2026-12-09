/**
 * Model picker preferences saved on this device: hidden and hand-ordered
 * models keyed by the native environment's persistence identity.
 * Historical conversations keep their original lists when resumed.
 */
import type { ModelOption } from "@melonsmasher/noli-contracts";

export type ModelSort = "custom" | "provider" | "name" | "context";
export const MODEL_SORTS: ModelSort[] = ["custom", "provider", "name", "context"];

const KEY = "noli.models";

type Saved = {
  hidden: Record<string, string[]>;
  order: Record<string, string[]>;
  sort: ModelSort;
};

const isString = (v: unknown): v is string => typeof v === "string";

/** Saved per-profile lists, dropping anything malformed. */
function lists(value: unknown): Record<string, string[]> {
  if (!value || typeof value !== "object" || Array.isArray(value)) return {};
  return Object.fromEntries(Object.entries(value).map(([k, v]) => [k, Array.isArray(v) ? v.filter(isString) : []]));
}

function parse(text: string | null): Saved {
  try {
    const raw = JSON.parse(text ?? "{}") as Record<string, unknown>;
    return {
      hidden: lists(raw.hidden),
      order: lists(raw.order),
      sort: MODEL_SORTS.includes(raw.sort as ModelSort) ? (raw.sort as ModelSort) : "custom",
    };
  } catch {
    return { hidden: {}, order: {}, sort: "custom" };
  }
}

const byName = (a: ModelOption, b: ModelOption) => a.name.localeCompare(b.name, undefined, { numeric: true });

/**
 * A managed model's transport provider follows the accounts serving it (a Codex
 * subscription or an OpenAI API key), so its saved preference follows the model
 * id. Role providers and other environments' selectors stay exact.
 */
function preferenceKey(id: string): string {
  const separator = id.indexOf("/");
  return separator > 0 && id.startsWith("noli-") && !id.startsWith("noli-role-") ? id.slice(separator + 1) : id;
}

class ModelPreferences {
  hidden = $state<Record<string, string[]>>({});
  order = $state<Record<string, string[]>>({});
  sort = $state<ModelSort>("custom");

  init(): () => void {
    let saved: string | null = null;
    try { saved = localStorage.getItem(KEY); } catch { /* No storage: session-only preferences. */ }
    Object.assign(this, parse(saved));
    const sync = (event: StorageEvent) => {
      if (event.key === KEY || event.key === null) Object.assign(this, parse(event.newValue));
    };
    window.addEventListener("storage", sync);
    return () => window.removeEventListener("storage", sync);
  }

  #save() {
    try {
      const saved: Saved = { hidden: this.hidden, order: this.order, sort: this.sort };
      localStorage.setItem(KEY, JSON.stringify(saved));
    } catch { /* Session-only without storage. */ }
  }

  isHidden(profile: string, model: string): boolean {
    const key = preferenceKey(model);
    return this.hidden[profile]?.some(id => preferenceKey(id) === key) ?? false;
  }

  /** Hides or shows `models` in `profile`'s picker lists. */
  setHidden(profile: string, models: string[], hidden: boolean) {
    const keys = new Set(models.map(preferenceKey));
    const current = (this.hidden[profile] ?? []).filter(id => !keys.has(preferenceKey(id)));
    this.hidden = { ...this.hidden, [profile]: hidden ? [...current, ...models] : current };
    this.#save();
  }

  /**
   * Moves `model` one place up (`-1`) or down (`1`) among `models` in
   * custom order, saving the whole order so later catalog additions
   * append after it.
   */
  move(profile: string, models: ModelOption[], model: string, delta: -1 | 1) {
    const ids = this.sorted(profile, models, "custom").map((m) => m.id);
    const from = ids.indexOf(model);
    const to = from + delta;
    if (from < 0 || to < 0 || to >= ids.length) return;
    [ids[from], ids[to]] = [ids[to]!, ids[from]!];
    this.order = { ...this.order, [profile]: ids };
    this.#save();
  }

  /** Forgets `profile`'s hand order, back to OMP's. */
  resetOrder(profile: string) {
    const { [profile]: _, ...rest } = this.order;
    this.order = rest;
    this.#save();
  }

  setSort(sort: ModelSort) {
    this.sort = sort;
    this.#save();
  }

  /** `models` in `profile`'s hand order; unordered models follow in OMP's order. */
  #custom(profile: string, models: ModelOption[]): ModelOption[] {
    const order = this.order[profile] ?? [];
    const rank = new Map(order.map((id, i) => [preferenceKey(id), i]));
    return models
      .map((m, i) => ({ m, r: rank.get(preferenceKey(m.id)) ?? order.length + i }))
      .sort((a, b) => a.r - b.r)
      .map(({ m }) => m);
  }

  /** `models` in the chosen sort; `custom` is the order set in Settings. */
  sorted(profile: string, models: ModelOption[], sort: ModelSort = this.sort): ModelOption[] {
    // Native quick-pick routes can still back saved roles, never provider rows.
    models = models.filter(model => model.metadata?.visibility !== "shortcut");
    switch (sort) {
      case "custom":
        return this.#custom(profile, models);
      case "name":
        return models.toSorted(byName);
      case "context":
        return models.toSorted((a, b) => (b.context_window ?? 0) - (a.context_window ?? 0) || byName(a, b));
      case "provider":
        return models.toSorted((a, b) => a.provider.localeCompare(b.provider) || byName(a, b));
    }
  }

  /** What `profile`'s picker lists: visible models, sorted. */
  visible(profile: string, models: ModelOption[]): ModelOption[] {
    const hidden = new Set((this.hidden[profile] ?? []).map(preferenceKey));
    return this.sorted(profile, models.filter((m) => !hidden.has(preferenceKey(m.id))));
  }
}

export const modelPreferences = new ModelPreferences();
