/// <reference types="bun" />
import { afterEach, beforeEach, expect, spyOn, test, vi } from "bun:test";
import { createPlayer } from "./player";

class RadioAudio extends EventTarget {
  dataset = {};
  volume = 1;
  paused = true;
  ended = false;
  src = "";
  pause() { this.paused = true; this.dispatchEvent(new Event("pause")); }
  async play() { this.paused = false; this.dispatchEvent(new Event("playing")); }
  removeAttribute() { this.src = ""; }
  load() {}
  remove() {}
}

let now = 0;
let audio: RadioAudio;
let gain: { value: number };
let dispose: () => void;
let saved: Map<string, unknown>;
const originals = new Map<string, PropertyDescriptor | undefined>();

beforeEach(() => {
  vi.useFakeTimers();
  now = 0;
  spyOn(performance, "now").mockImplementation(() => now);
  const node = () => ({ connect() {}, disconnect() {} });
  const globals = {
    window: new EventTarget(),
    document: Object.assign(new EventTarget(), { body: { append(element: RadioAudio) { audio = element; } } }),
    navigator: { userAgent: "AppleWebKit Safari" },
    Audio: RadioAudio,
    AudioContext: class {
      state = "running";
      destination = {};
      createAnalyser() { return node(); }
      createMediaElementSource() { return node(); }
      createGain() { gain = { value: 1 }; return { ...node(), gain }; }
      async resume() {}
      async suspend() {}
      async close() {}
    },
    BroadcastChannel: class { postMessage() {} close() {} },
  };
  for (const [key, value] of Object.entries(globals)) {
    originals.set(key, Object.getOwnPropertyDescriptor(globalThis, key));
    Object.defineProperty(globalThis, key, { configurable: true, writable: true, value });
  }
  saved = new Map([["local.volume", 70]]);
});

function harness(metered = false) {
  if (metered) Object.defineProperty(navigator, "userAgent", { value: "Chrome" });
  return createPlayer({
    storage: { get: (key: string, fallback: unknown) => saved.get(key) ?? fallback, set: (key: string, value: unknown) => saved.set(key, value) },
    onDispose: (cleanup: () => void) => { dispose = cleanup; },
  });
}

afterEach(() => {
  dispose();
  vi.restoreAllMocks();
  vi.clearAllTimers();
  vi.useRealTimers();
  for (const [key, descriptor] of originals) {
    if (descriptor) Object.defineProperty(globalThis, key, descriptor);
    else Reflect.deleteProperty(globalThis, key);
  }
  originals.clear();
});

const recording = (active: boolean) => window.dispatchEvent(new CustomEvent("noli:dictation-recording", { detail: active }));
function advance(milliseconds: number) {
  for (let elapsed = 0; elapsed < milliseconds; elapsed += 25) {
    now += 25;
    vi.advanceTimersByTime(25);
  }
}

for (const metered of [false, true]) {
  test(`${metered ? "Web Audio" : "media element"}: capped ducking keeps playback live and fades back over three seconds`, async () => {
    const player = harness(metered);
    await player.play();
    expect(player.sampleFreshness.get()).toBe(metered ? 'fresh' : 'unavailable');
    const output = metered ? gain : audio;
    const level = () => metered ? gain.value : audio.volume;
    recording(true);
    expect(level()).toBeCloseTo(.1);
    expect(audio.paused).toBe(false);
    expect(player.status.get()).toBe("live");
    expect(player.volume.get()).toBe(70);
    expect(saved.get("local.volume")).toBe(70);
    recording(true);
    recording(false);
    advance(1500);
    expect(level()).toBeCloseTo(.4);
    recording(false);
    advance(1500);
    expect(level()).toBeCloseTo(.7);
    expect(metered ? gain : audio).toBe(output);
    expect(audio.paused).toBe(false);
    expect(player.status.get()).toBe("live");
    player.setVolume(25);
    recording(true);
    expect(level()).toBeCloseTo(.05);
    recording(false);
    advance(3000);
    expect(level()).toBeCloseTo(.25);
  });
}

test("recording interrupts restoration; user volume and mute override an in-flight fade", async () => {
  const player = harness();
  await player.play();
  recording(true); recording(false); advance(1500);
  expect(audio.volume).toBeCloseTo(.4);
  recording(true); advance(3000);
  expect(audio.volume).toBeCloseTo(.1);
  player.setVolume(30);
  expect(audio.volume).toBeCloseTo(.06);
  recording(false); advance(500);
  player.mute(); advance(3000);
  expect(audio.volume).toBe(0);
  expect(player.volume.get()).toBe(0);
  player.mute();
  expect(audio.volume).toBeCloseTo(.3);
  recording(true); recording(false); advance(500);
  player.setVolume(45); advance(3000);
  expect(audio.volume).toBeCloseTo(.45);
  expect(saved.get("local.volume")).toBe(45);
});

test("station replacement stays ducked; finishing dictation cannot resume an intentional pause", async () => {
  const player = harness();
  await player.play();
  recording(true);
  player.next();
  await Promise.resolve();
  expect(audio.volume).toBeCloseTo(.1);
  expect(audio.paused).toBe(false);
  player.stop();
  recording(false); advance(3000);
  expect(player.status.get()).toBe("paused");
  expect(audio.paused).toBe(true);
  await player.play();
  expect(audio.volume).toBeCloseTo(.7);
  recording(true); recording(false); advance(500);
  dispose(); advance(3000);
  expect(player.status.get()).toBe("paused");
  expect(audio.paused).toBe(true);
});
