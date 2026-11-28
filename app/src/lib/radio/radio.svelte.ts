import { untrack } from "svelte";
import { PRESETS, type RadioStorage, type Station } from "@melonsmasher/noli-presentation/radio";
import { createPlayer, type RadioPlayer, type RadioPlayerContext } from "./player";

/** Device-local radio preferences under `noli.radio.*`. */
export const radioStorage: RadioStorage = {
  get(key, fallback) { try { return JSON.parse(localStorage.getItem(`noli.radio.${key}`) ?? "null") ?? fallback; } catch { return fallback; } },
  set(key, value) { try { localStorage.setItem(`noli.radio.${key}`, JSON.stringify(value)); } catch { /* Private/read-only storage still permits playback. */ } },
};

/**
 * The window's one radio player. Every left rail shows a radio button (the
 * inbox rail stays mounted behind Settings, which has its own), so playback
 * lives here, not in a button, and survives rails hiding or unmounting.
 */
export class Radio {
  enabled = $state(false);
  player = $state<RadioPlayer | null>(null);
  station = $state<Station>(PRESETS[0]!);
  favorites = $state<Station[]>([]);
  status = $state("paused");
  volume = $state(25);
  mode = $state("levels");
  freshness = $state("waiting");
  samplingError = $state("");
  /** The window is not minimized or in a background tab. */
  pageVisible = $state(true);
  #reducedMotion = $state(false);
  #surfaces = $state(0);
  readonly active = $derived(this.status === "live" || this.status === "connecting");
  readonly freshnessLabel = $derived(this.mode === "activity" ? "Visualizer unavailable" : this.freshness === "stale" ? "Visualization delayed" : this.freshness === "unavailable" ? `Visualizer unavailable: ${this.samplingError}` : this.freshness === "waiting" ? "Waiting for visualization samples" : "");
  /** A shown radio button may animate: the page is visible and motion is allowed. */
  readonly drawing = $derived(this.#surfaces > 0 && this.pageVisible && !this.#reducedMotion);
  #users = 0;
  #stop = () => {};
  #dispose = () => {};
  readonly #create: (context: RadioPlayerContext) => RadioPlayer;

  /** `create` is a test seam; the app's one instance uses the real player. */
  constructor(create: (context: RadioPlayerContext) => RadioPlayer = createPlayer) {
    this.#create = create;
  }

  /** Starts the radio for its first rail; the last rail's release stops it. */
  connect(): () => void {
    if (this.#users++ === 0) this.#stop = this.#start();
    return () => { if (--this.#users === 0) { this.#stop(); this.#stop = () => {}; } };
  }

  /** Counts a radio button on screen; visualization samples only while one is. Safe to call from an effect. */
  show(): () => void {
    untrack(() => this.#surfaces++);
    let shown = true;
    return () => { if (shown) { shown = false; untrack(() => this.#surfaces--); } };
  }

  setEnabled(value: boolean): void {
    if (this.enabled === value) return;
    this.enabled = value;
    if (!value) { this.#dispose(); this.#dispose = () => {}; this.player = null; return; }
    const cleanups: (() => void)[] = [];
    const player = this.#create({ storage: radioStorage, onDispose: (fn: () => void) => cleanups.push(fn) });
    this.player = player;
    cleanups.push(
      player.station.subscribe((v: Station) => this.station = v),
      player.favorites.subscribe((v: Station[]) => this.favorites = v),
      player.status.subscribe((v: string) => this.status = v),
      player.volume.subscribe((v: number) => this.volume = v),
      player.meterMode.subscribe((v: string) => this.mode = v),
      player.sampleFreshness.subscribe((v: string) => this.freshness = v),
      player.samplingError.subscribe((v: string) => this.samplingError = v),
    );
    this.#dispose = () => { for (const fn of cleanups) fn(); };
  }

  #start(): () => void {
    this.setEnabled(radioStorage.get("enabled", false) === true);
    const motion = matchMedia("(prefers-reduced-motion: reduce)");
    const visibility = () => { this.pageVisible = !document.hidden; };
    const preference = () => { this.#reducedMotion = motion.matches; };
    visibility(); preference();
    document.addEventListener("visibilitychange", visibility);
    motion.addEventListener("change", preference);
    const change = (event: Event) => this.setEnabled((event as CustomEvent<boolean>).detail);
    const sync = (event: StorageEvent) => { if (event.key === "noli.radio.enabled") this.setEnabled(event.newValue === "true"); };
    window.addEventListener("noli:radio-enabled", change);
    window.addEventListener("storage", sync);
    const effects = $effect.root(() => {
      $effect(() => { this.player?.setVisualizationVisible(this.drawing); });
    });
    return () => {
      effects();
      this.setEnabled(false);
      window.removeEventListener("noli:radio-enabled", change);
      window.removeEventListener("storage", sync);
      document.removeEventListener("visibilitychange", visibility);
      motion.removeEventListener("change", preference);
    };
  }
}

export const radio = new Radio();
