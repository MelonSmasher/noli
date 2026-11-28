import { afterEach, expect, test } from "bun:test";
import type { RadioPlayer, RadioPlayerContext } from "./player";
import { Radio } from "./radio.svelte";

// The module is compiled against Svelte's client runtime (test/svelte-runes.ts); flush its effects with that same
// instance. A static `svelte` import would resolve to Bun's server runtime, so load the client file by path.
const { flush } = await import(new URL("../../../node_modules/svelte/src/internal/client/index.js", import.meta.url).href) as { flush(): void };

const originals = new Map<string, PropertyDescriptor | undefined>();
function stub(key: string, value: unknown) {
  if (!originals.has(key)) originals.set(key, Object.getOwnPropertyDescriptor(globalThis, key));
  Object.defineProperty(globalThis, key, { value, configurable: true, writable: true });
}
afterEach(() => {
  for (const [key, descriptor] of originals) {
    if (descriptor) Object.defineProperty(globalThis, key, descriptor);
    else Reflect.deleteProperty(globalThis, key);
  }
  originals.clear();
});

/** A browser window with a saved enable flag, page visibility and a reduced-motion query. */
function browser(enabled: boolean) {
  const saved = new Map([["noli.radio.enabled", JSON.stringify(enabled)]]);
  const window = new EventTarget();
  const document = Object.assign(new EventTarget(), { hidden: false });
  const motion = Object.assign(new EventTarget(), { matches: false });
  stub("window", window);
  stub("document", document);
  stub("localStorage", { getItem: (key: string) => saved.get(key) ?? null, setItem: (key: string, value: string) => saved.set(key, value) });
  stub("matchMedia", () => motion);
  return {
    toggle: (value: boolean) => window.dispatchEvent(new CustomEvent("noli:radio-enabled", { detail: value })),
    hide: (hidden: boolean) => { document.hidden = hidden; document.dispatchEvent(new Event("visibilitychange")); },
    reduceMotion: (matches: boolean) => { motion.matches = matches; motion.dispatchEvent(new Event("change")); },
  };
}

/** Players that record visualization requests and count live subscriptions. */
function players() {
  const made: { visible: boolean[]; subscribers: () => number; disposed: boolean }[] = [];
  function create(context: RadioPlayerContext): RadioPlayer {
    let subscribers = 0;
    const record = { visible: [] as boolean[], subscribers: () => subscribers, disposed: false };
    context.onDispose(() => { record.disposed = true; });
    const atom = <T>(value: T) => ({ get: () => value, subscribe(run: (value: T) => void) { subscribers++; run(value); return () => { subscribers--; }; } });
    made.push(record);
    const ignore = () => {};
    return {
      station: atom({ id: "fixture", name: "Fixture FM", url: "https://radio.test/fixture" }), favorites: atom([]), status: atom("live"), volume: atom(40), open: atom(false),
      meterMode: atom("levels"), sampleFreshness: atom("fresh"), samplingError: atom(""),
      setVisualizationVisible: (visible: boolean) => { record.visible.push(visible); }, refreshSampleFreshness: () => "fresh",
      play: async () => {}, stop: ignore, toggle: ignore, next: ignore, setVolume: ignore, mute: ignore, favorite: ignore, waveform: (columns: number) => Array(columns).fill(0),
    };
  }
  return { made, create };
}

test("the radio follows the saved setting and the Settings toggle, keeping one player for every rail", () => {
  const page = browser(true);
  const { made, create } = players();
  const radio = new Radio(create);
  const inbox = radio.connect();
  const settings = radio.connect();
  expect(radio.enabled).toBe(true);
  expect(made).toHaveLength(1);
  expect(radio.station.name).toBe("Fixture FM");
  expect(radio.status).toBe("live");

  // Settings' rail unmounting leaves the inbox rail's playback alone.
  settings();
  expect(radio.player).not.toBeNull();
  expect(made[0]!.disposed).toBe(false);

  page.toggle(false);
  expect(radio.enabled).toBe(false);
  expect(radio.player).toBeNull();
  expect(made[0]!.subscribers()).toBe(0);
  page.toggle(true);
  expect(made).toHaveLength(2);

  inbox();
  expect(radio.player).toBeNull();
  expect(made[1]!.subscribers()).toBe(0);
  // Released: the toggle no longer reaches it.
  page.toggle(true);
  expect(made).toHaveLength(2);
});

test("a disabled radio creates no player until it is enabled", () => {
  const page = browser(false);
  const { made, create } = players();
  const radio = new Radio(create);
  const release = radio.connect();
  expect(radio.enabled).toBe(false);
  expect(made).toHaveLength(0);
  page.toggle(true);
  expect(made).toHaveLength(1);
  release();
});

test("visualization runs only while a shown radio button is on a visible page with motion allowed", () => {
  const page = browser(true);
  const { made, create } = players();
  const radio = new Radio(create);
  const release = radio.connect();
  const visible = () => { flush(); return made[0]!.visible.at(-1); };
  // Mounted but hidden (the inbox rail behind Settings, or a collapsed sidebar).
  expect(visible()).toBe(false);

  const inbox = radio.show();
  expect(visible()).toBe(true);
  const settings = radio.show();
  inbox();
  inbox();
  expect(visible()).toBe(true);
  settings();
  expect(visible()).toBe(false);

  const shown = radio.show();
  expect(visible()).toBe(true);
  page.hide(true);
  expect(visible()).toBe(false);
  page.hide(false);
  expect(visible()).toBe(true);
  page.reduceMotion(true);
  expect(visible()).toBe(false);
  page.reduceMotion(false);
  expect(visible()).toBe(true);
  shown();
  release();
});
