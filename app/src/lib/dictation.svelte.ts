import { invoke, isTauri } from "@tauri-apps/api/core";
import { listen } from "@tauri-apps/api/event";

export interface DictationModel {
  id: string;
  name: string;
  languages: string[];
  download_bytes: number;
  installed_bytes: number;
  installed: boolean;
  license: string;
  source_url: string;
  base_model: string;
  attribution: string;
  license_url: string;
}

export interface DictationStatus {
  enabled: boolean;
  selected_model: string | null;
  active_model: string | null;
  microphone: string | null;
  models: DictationModel[];
  download: { model_id: string; received: number; total: number } | null;
  error: string | null;
}

export interface DictationHotkey {
  code: string;
  alt: boolean;
  ctrl: boolean;
  meta: boolean;
  shift: boolean;
}

export interface DictationPreferences {
  mode: "toggle" | "push";
  autoSend: boolean;
  hotkey: DictationHotkey;
}

export interface DictationConfiguration {
  enabled?: boolean;
  modelId?: string;
  microphone?: string | null;
}

const STORAGE_KEY = "noli.dictation.preferences";
const DEFAULT_HOTKEY: DictationHotkey = { code: "Space", alt: true, ctrl: false, meta: false, shift: false };
const UNSUPPORTED = "Dictation needs the Noli desktop app.";
const MODIFIER_CODES: Record<string, true> = { AltLeft: true, AltRight: true, ControlLeft: true, ControlRight: true, MetaLeft: true, MetaRight: true, ShiftLeft: true, ShiftRight: true };

function readPreferences(): DictationPreferences {
  try {
    const value = JSON.parse(localStorage.getItem(STORAGE_KEY) ?? "null");
    const hotkey = value?.hotkey;
    if ((value?.mode === "toggle" || value?.mode === "push") && hotkey && typeof hotkey.code === "string" && hotkey.code && !Object.hasOwn(MODIFIER_CODES, hotkey.code)
      && [hotkey.alt, hotkey.ctrl, hotkey.meta, hotkey.shift].every(flag => typeof flag === "boolean")) {
      return { mode: value.mode, autoSend: value.autoSend === true, hotkey: { code: hotkey.code, alt: hotkey.alt, ctrl: hotkey.ctrl, meta: hotkey.meta, shift: hotkey.shift } };
    }
  } catch { /* Use defaults when local storage is unavailable or invalid. */ }
  return { mode: "toggle", autoSend: false, hotkey: { ...DEFAULT_HOTKEY } };
}

function errorMessage(error: unknown): string {
  if (error instanceof Error) return error.message;
  if (typeof error === "object" && error !== null && "message" in error) return String(error.message);
  return String(error);
}

function keyLabel(code: string): string {
  if (code === "Space") return "Space";
  if (code.startsWith("Key")) return code.slice(3);
  if (code.startsWith("Digit")) return code.slice(5);
  if (code.startsWith("Arrow")) return code.slice(5);
  return code;
}

class Dictation {
  status = $state<DictationStatus | null>(null);
  supported = $state(false);
  loading = $state(false);
  busy = $state(false);
  preferences = $state<DictationPreferences>({ mode: "toggle", autoSend: false, hotkey: { ...DEFAULT_HOTKEY } });
  #commandError = $state<string | null>(null);
  error = $derived(this.#commandError ?? this.status?.error ?? null);
  shortcutLabel = $derived.by(() => {
    const mac = typeof navigator !== "undefined" && /Mac/i.test(navigator.platform);
    const hotkey = this.preferences.hotkey;
    return [hotkey.ctrl && "Ctrl", hotkey.alt && (mac ? "Option" : "Alt"), hotkey.shift && "Shift", hotkey.meta && (mac ? "Command" : "Meta"), keyLabel(hotkey.code)].filter(Boolean).join("+");
  });

  #initialization: Promise<void> | null = null;
  #preferencesInitialized = false;
  #listening = false;
  #eventVersion = 0;
  #transcripts = new Set<(recordingId: string, text: string, error?: string) => void>();

  onTranscript(listener: (recordingId: string, text: string, error?: string) => void): () => void {
    this.#transcripts.add(listener);
    return () => { this.#transcripts.delete(listener); };
  }

  init(): Promise<void> {
    if (typeof window === "undefined") return Promise.resolve();
    if (!this.#preferencesInitialized) {
      this.#preferencesInitialized = true;
      this.preferences = readPreferences();
      // The singleton and these listeners live for the lifetime of the app.
      window.addEventListener("storage", event => {
        if (event.key === STORAGE_KEY || event.key === null) this.preferences = readPreferences();
      });
    }
    this.supported = isTauri();
    if (!this.supported) {
      this.#commandError = UNSUPPORTED;
      return Promise.resolve();
    }
    if (this.status) return Promise.resolve();
    if (this.#initialization) return this.#initialization;
    this.#initialization = this.#initialize().finally(() => { this.#initialization = null; });
    return this.#initialization;
  }

  async #initialize() {
    this.loading = true;
    this.#commandError = null;
    try {
      if (!this.#listening) {
        const unlistenStatus = await listen<DictationStatus>("noli://dictation", event => {
          this.#eventVersion += 1;
          this.status = event.payload;
        });
        try {
          await listen<{ recording_id: string; text: string; error?: string }>("noli://dictation-transcript", event => {
            for (const listener of this.#transcripts) listener(event.payload.recording_id, event.payload.text, event.payload.error);
          });
        } catch (error) {
          unlistenStatus();
          throw error;
        }
        this.#listening = true;
      }
      const version = this.#eventVersion;
      const status = await invoke<DictationStatus>("dictation_status");
      if (version === this.#eventVersion) this.status = status;
    } catch (error) {
      this.#commandError = errorMessage(error);
    } finally {
      this.loading = false;
    }
  }

  async #request<T>(command: string, args?: Record<string, unknown>): Promise<T> {
    await this.init();
    if (!this.supported) throw new Error(UNSUPPORTED);
    this.#commandError = null;
    try {
      return await invoke<T>(command, args);
    } catch (error) {
      this.#commandError = errorMessage(error);
      throw error;
    }
  }

  async #update(command: string, args?: Record<string, unknown>): Promise<DictationStatus> {
    this.busy = true;
    try {
      await this.init();
      const version = this.#eventVersion;
      const status = await this.#request<DictationStatus>(command, args);
      // A progress event can be newer than the command's returned snapshot.
      if (version === this.#eventVersion) this.status = status;
      return status;
    } finally {
      this.busy = false;
    }
  }

  configure(configuration: DictationConfiguration): Promise<DictationStatus> {
    const args = { ...configuration };
    // Native omission means unchanged; an empty string selects system default.
    if (args.microphone === null) args.microphone = "";
    return this.#update("dictation_configure", args);
  }

  delete(modelId: string): Promise<DictationStatus> {
    return this.#update("dictation_delete", { modelId });
  }

  cancelDownload(): Promise<DictationStatus> {
    return this.#update("dictation_cancel_download");
  }

  microphones(): Promise<string[]> {
    return this.#request<string[]>("dictation_microphones");
  }

  start(recordingId: string): Promise<void> {
    return this.#request<void>("dictation_start", { recordingId });
  }

  stop(recordingId: string): Promise<{ text: string }> {
    return this.#request<{ text: string }>("dictation_stop", { recordingId });
  }

  cancel(recordingId: string): Promise<void> {
    return this.#request<void>("dictation_cancel", { recordingId });
  }

  setMode(mode: DictationPreferences["mode"]) {
    this.preferences = { ...this.preferences, mode };
    this.#savePreferences();
  }

  setAutoSend(autoSend: boolean) {
    this.preferences = { ...this.preferences, autoSend };
    this.#savePreferences();
  }

  setHotkey(hotkey: DictationHotkey) {
    this.preferences = { ...this.preferences, hotkey: { ...hotkey } };
    this.#savePreferences();
  }

  resetHotkey() {
    this.setHotkey(DEFAULT_HOTKEY);
  }

  captureHotkey(event: KeyboardEvent): boolean {
    if (!event.code || Object.hasOwn(MODIFIER_CODES, event.code) || event.isComposing || event.repeat) return false;
    this.setHotkey({ code: event.code, alt: event.altKey, ctrl: event.ctrlKey, meta: event.metaKey, shift: event.shiftKey });
    return true;
  }

  matchesHotkey(event: KeyboardEvent): boolean {
    const hotkey = this.preferences.hotkey;
    return !event.isComposing && event.code === hotkey.code && event.altKey === hotkey.alt && event.ctrlKey === hotkey.ctrl && event.metaKey === hotkey.meta && event.shiftKey === hotkey.shift;
  }

  releaseHotkey(event: KeyboardEvent): boolean {
    const hotkey = this.preferences.hotkey;
    return event.code === hotkey.code
      || (hotkey.alt && event.code.startsWith("Alt"))
      || (hotkey.ctrl && event.code.startsWith("Control"))
      || (hotkey.meta && event.code.startsWith("Meta"))
      || (hotkey.shift && event.code.startsWith("Shift"));
  }

  #savePreferences() {
    try { localStorage.setItem(STORAGE_KEY, JSON.stringify(this.preferences)); }
    catch { /* Preferences remain usable for this app session. */ }
  }
}

export const dictation = new Dictation();
