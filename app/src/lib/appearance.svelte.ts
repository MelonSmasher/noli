import {
  daylightAt, daylightLabel, EVERGRUV_ID, evergruvTheme, isRecord, paletteFor, terminalVariantFor,
  type Appearance, type Theme, type ThemeVariant,
} from "@melonsmasher/noli-presentation/themes";

// The active color theme and its style. Themes are VS Code color-theme
// extensions: Evergruv ships with the app, others come from Open VSX. A
// theme's light and dark variants are its styles; automatic modes use the
// chosen light and dark variants, following either the OS or daylight.

export type Mode = "system" | "day-night" | Appearance;
type Choice = { theme: string; mode: Mode; light: string | null; dark: string | null };

const CHOICE_KEY = "noli.theme";
const INSTALLED_KEY = "noli.themes";
export const DEFAULT_THEME = EVERGRUV_ID;

function validTheme(value: unknown): value is Theme {
  return isRecord(value) && typeof value.id === "string" && typeof value.name === "string" && typeof value.publisher === "string" &&
    typeof value.version === "string" && Array.isArray(value.variants) && value.variants.length > 0 &&
    value.variants.every((v) => isRecord(v) && typeof v.label === "string" && (v.appearance === "light" || v.appearance === "dark") &&
      isRecord(v.colors) && Object.values(v.colors).every((c) => typeof c === "string"));
}

function read<T>(key: string, parse: (value: unknown) => T, fallback: T): T {
  try {
    const raw = localStorage.getItem(key);
    return raw === null ? fallback : parse(JSON.parse(raw));
  } catch {
    return fallback;
  }
}

class AppearancePreference {
  /** Evergruv, rebuilt from the package's bundled extension files on every launch. */
  readonly builtin = evergruvTheme();
  installed = $state<Theme[]>([]);
  choice = $state<Choice>({ theme: DEFAULT_THEME, mode: "system", light: null, dark: null });
  /** Whether the OS currently prefers dark. */
  private systemDark = $state(true);
  private now = $state(new Date());
  private timeZone = $state(Intl.DateTimeFormat().resolvedOptions().timeZone);
  daylight = $derived(daylightAt(this.now, this.timeZone));
  daylightDescription = $derived(`${daylightLabel(this.daylight)} · ${this.timeZone}`);

  themes = $derived([this.builtin, ...this.installed]);
  theme = $derived(this.themes.find((t) => t.id === this.choice.theme) ?? this.builtin);
  /** The variant System uses for each appearance; a single-appearance theme uses its own for both. */
  slots = $derived.by(() => {
    const { variants } = this.theme;
    const slot = (appearance: Appearance) => {
      const saved = this.choice[appearance];
      return variants.find((v) => v.appearance === appearance && v.label === saved) ?? variants.find((v) => v.appearance === appearance);
    };
    const light = slot("light");
    const dark = slot("dark");
    return { light: light ?? dark!, dark: dark ?? light! };
  });
  appearance = $derived<Appearance>(this.choice.mode === "system" ? (this.systemDark ? "dark" : "light")
    : this.choice.mode === "day-night" ? (this.daylight.dark ? "dark" : "light") : this.choice.mode);
  variant = $derived<ThemeVariant>(this.slots[this.appearance]);
  /** The terminal is always dark; see `terminalVariantFor`. */
  terminalVariant = $derived<ThemeVariant>(terminalVariantFor(this.slots.dark, this.builtin));

  init(): () => void {
    const media = matchMedia("(prefers-color-scheme: dark)");
    const load = () => {
      this.installed = read(INSTALLED_KEY, (v) => (Array.isArray(v) ? v.filter(validTheme).filter((t) => t.id !== DEFAULT_THEME) : []), []);
      this.choice = read(CHOICE_KEY, (v) => (isRecord(v) && typeof v.theme === "string" && (v.mode === "system" || v.mode === "day-night" || v.mode === "light" || v.mode === "dark")
        ? { theme: v.theme, mode: v.mode, light: typeof v.light === "string" ? v.light : null, dark: typeof v.dark === "string" ? v.dark : null }
        : this.choice), this.choice);
    };
    load();
    this.systemDark = media.matches;
    const change = () => { this.systemDark = media.matches; };
    media.addEventListener("change", change);
    const sync = (event: StorageEvent) => { if (event.key === CHOICE_KEY || event.key === INSTALLED_KEY || event.key === null) load(); };
    window.addEventListener("storage", sync);
    // Recheck on wake/focus and every minute, including midnight, DST and zone changes.
    const updateDaylight = () => {
      this.now = new Date();
      this.timeZone = Intl.DateTimeFormat().resolvedOptions().timeZone;
    };
    updateDaylight();
    const daylightTimer = window.setInterval(updateDaylight, 60_000);
    window.addEventListener("focus", updateDaylight);
    document.addEventListener("visibilitychange", updateDaylight);
    const stopApply = $effect.root(() => {
      $effect(() => {
        const root = document.documentElement;
        for (const [name, value] of Object.entries(paletteFor(this.variant))) root.style.setProperty(name, value);
        root.style.colorScheme = this.variant.appearance;
      });
    });
    return () => {
      stopApply();
      clearInterval(daylightTimer);
      window.removeEventListener("focus", updateDaylight);
      document.removeEventListener("visibilitychange", updateDaylight);
      window.removeEventListener("storage", sync);
      media.removeEventListener("change", change);
    };
  }

  private save(choice: Choice) {
    this.choice = choice;
    try { localStorage.setItem(CHOICE_KEY, JSON.stringify(choice)); } catch { /* The choice still applies for this session. */ }
  }

  private persistInstalled(themes: Theme[]) {
    this.installed = themes;
    try { localStorage.setItem(INSTALLED_KEY, JSON.stringify(themes)); } catch { /* Installed for this session only. */ }
  }

  /** Switches theme, keeping the current mode (System stays System). */
  useTheme(id: string) {
    this.save({ theme: id, mode: this.choice.mode, light: null, dark: null });
  }

  /** Automatic mode, or a variant that also becomes that appearance's automatic slot. */
  setStyle(style: "system" | "day-night" | ThemeVariant) {
    this.save(typeof style === "string"
      ? { ...this.choice, mode: style }
      : { ...this.choice, mode: style.appearance, [style.appearance]: style.label });
  }

  /** Adds or updates an installed theme and makes it active. */
  install(theme: Theme) {
    this.persistInstalled([...this.installed.filter((t) => t.id !== theme.id), theme]);
    this.useTheme(theme.id);
  }

  remove(id: string) {
    this.persistInstalled(this.installed.filter((t) => t.id !== id));
    if (this.choice.theme === id) this.useTheme(DEFAULT_THEME);
  }
}

export const appearance = new AppearancePreference();
