export const DEFAULT_TERMINAL_FONT = "JetBrains Mono Nerd Font";
const STORAGE_KEY = "noli.terminalFont";
const PREDICTION_KEY = "noli.terminalPrediction";
const HEIGHT_KEY = "noli.terminalHeight";
const INTEGRATION_KEY = "noli.terminalShellIntegration";
/** Panel height used before the user resizes it, in CSS pixels. */
export const DEFAULT_TERMINAL_HEIGHT = 280;

/** Predictive local echo: shown when the measured echo is slow, always, or never. */
export type TerminalPrediction = "adaptive" | "always" | "never";
const PREDICTIONS: Record<TerminalPrediction, true> = { adaptive: true, always: true, never: true };
const isPrediction = (value: string | null): value is TerminalPrediction => value !== null && Object.hasOwn(PREDICTIONS, value);

class TerminalAppearancePreference {
  fontOverride = $state("");
  // Treat the override as one family name, not executable CSS or a fallback list.
  fontFamily = $derived(`${JSON.stringify(this.fontOverride || DEFAULT_TERMINAL_FONT)}, ${JSON.stringify(DEFAULT_TERMINAL_FONT)}, monospace`);
  prediction = $state<TerminalPrediction>("adaptive");
  /** Start new shells with shell integration, which predictive echo needs at raw-mode prompts. Saved on this device. */
  shellIntegration = $state(true);
  /** Last panel height the user chose, saved on this device. */
  height = $state(DEFAULT_TERMINAL_HEIGHT);

  init(): () => void {
    const load = () => {
      try { this.fontOverride = localStorage.getItem(STORAGE_KEY)?.trim() ?? ""; }
      catch { this.fontOverride = ""; }
      try {
        const stored = localStorage.getItem(PREDICTION_KEY);
        this.prediction = isPrediction(stored) ? stored : "adaptive";
      } catch { this.prediction = "adaptive"; }
      try { this.shellIntegration = localStorage.getItem(INTEGRATION_KEY) !== "off"; }
      catch { this.shellIntegration = true; }
      try {
        const stored = Number(localStorage.getItem(HEIGHT_KEY));
        this.height = Number.isFinite(stored) && stored > 0 ? stored : DEFAULT_TERMINAL_HEIGHT;
      } catch { this.height = DEFAULT_TERMINAL_HEIGHT; }
    };
    load();
    const sync = (event: StorageEvent) => { if (event.key === STORAGE_KEY || event.key === PREDICTION_KEY || event.key === HEIGHT_KEY || event.key === INTEGRATION_KEY || event.key === null) load(); };
    window.addEventListener("storage", sync);
    return () => window.removeEventListener("storage", sync);
  }

  setFont(value: string) {
    this.fontOverride = value.trim();
    try {
      if (this.fontOverride) localStorage.setItem(STORAGE_KEY, this.fontOverride);
      else localStorage.removeItem(STORAGE_KEY);
    } catch { /* Session override works without storage. */ }
  }

  setPrediction(value: string) {
    if (!isPrediction(value)) return;
    this.prediction = value;
    try {
      if (value === "adaptive") localStorage.removeItem(PREDICTION_KEY);
      else localStorage.setItem(PREDICTION_KEY, value);
    } catch { /* Session override works without storage. */ }
  }

  setShellIntegration(on: boolean) {
    this.shellIntegration = on;
    try {
      if (on) localStorage.removeItem(INTEGRATION_KEY);
      else localStorage.setItem(INTEGRATION_KEY, "off");
    } catch { /* Session override works without storage. */ }
  }

  setHeight(value: number) {
    this.height = Math.round(value);
    try { localStorage.setItem(HEIGHT_KEY, String(this.height)); } catch { /* Session height works without storage. */ }
  }
}

export const terminalAppearance = new TerminalAppearancePreference();
