import { afterEach, beforeEach, expect, test, vi } from "vite-plus/test";

import { PRESETS } from "./core";
import { createPlayer, DICTATION_RECORDING_EVENT, type RadioPlayer } from "./player";

class FakeAudio extends EventTarget {
  dataset: Record<string, string> = {};
  hidden = false;
  preload = "";
  crossOrigin: string | null = null;
  volume = 1;
  paused = true;
  ended = false;
  src = "";
  pause() {
    this.paused = true;
    this.dispatchEvent(new Event("pause"));
  }
  async play() {
    this.paused = false;
    this.dispatchEvent(new Event("playing"));
  }
  removeAttribute() {
    this.src = "";
  }
  load() {}
  remove() {}
}

class FakeElement extends EventTarget {
  isContentEditable = false;
}
class FakeTextArea extends FakeElement {}

/** Channels of every window in the test, so a play in one reaches the others. */
const channels = new Set<FakeChannel>();
class FakeChannel {
  onmessage: ((event: MessageEvent) => void) | null = null;
  constructor() {
    channels.add(this);
  }
  postMessage(data: unknown) {
    for (const channel of channels) {
      if (channel !== this) channel.onmessage?.({ data } as MessageEvent);
    }
  }
  close() {
    channels.delete(this);
  }
}

let now = 0;
let audio: FakeAudio;
let gain: { value: number };
let saved: Map<string, unknown>;
const players: RadioPlayer[] = [];

beforeEach(() => {
  vi.useFakeTimers();
  now = 0;
  vi.spyOn(performance, "now").mockImplementation(() => now);
  const node = () => ({ connect() {}, disconnect() {} });
  vi.stubGlobal("window", new EventTarget());
  vi.stubGlobal(
    "document",
    Object.assign(new EventTarget(), {
      body: {
        append(element: FakeAudio) {
          audio = element;
        },
      },
    }),
  );
  vi.stubGlobal("navigator", { userAgent: "AppleWebKit Safari" });
  vi.stubGlobal("Audio", FakeAudio);
  vi.stubGlobal("HTMLElement", FakeElement);
  vi.stubGlobal("HTMLTextAreaElement", FakeTextArea);
  vi.stubGlobal("HTMLInputElement", class extends FakeElement {});
  vi.stubGlobal(
    "AudioContext",
    class {
      state = "running";
      sampleRate = 48_000;
      destination = {};
      createAnalyser() {
        return { ...node(), fftSize: 0, getFloatTimeDomainData() {} };
      }
      createMediaElementSource() {
        return node();
      }
      createGain() {
        gain = { value: 1 };
        return { ...node(), gain };
      }
      async resume() {}
      async suspend() {}
      async close() {}
    },
  );
  vi.stubGlobal("BroadcastChannel", FakeChannel);
  saved = new Map<string, unknown>([["local.volume", 70]]);
});

afterEach(() => {
  for (const player of players.splice(0)) player.dispose();
  channels.clear();
  vi.useRealTimers();
  vi.restoreAllMocks();
  vi.unstubAllGlobals();
});

function harness(metered = false) {
  if (metered) vi.stubGlobal("navigator", { userAgent: "Chrome" });
  const player = createPlayer({
    storage: {
      get: (key, fallback) => saved.get(key) ?? fallback,
      set: (key, value) => {
        saved.set(key, value);
      },
    },
    onChange: () => {},
  });
  players.push(player);
  return player;
}

const recording = (active: boolean) =>
  window.dispatchEvent(new CustomEvent(DICTATION_RECORDING_EVENT, { detail: active }));

function advance(milliseconds: number) {
  for (let elapsed = 0; elapsed < milliseconds; elapsed += 25) {
    now += 25;
    vi.advanceTimersByTime(25);
  }
}

test.each([
  { output: "media element", metered: false },
  { output: "Web Audio", metered: true },
])(
  "$output: capped ducking keeps playback live and fades back over three seconds",
  async ({ metered }) => {
    const player = harness(metered);
    await player.play();
    expect(player.state().meterMode).toBe(metered ? "levels" : "activity");
    const level = () => (metered ? gain.value : audio.volume);
    recording(true);
    expect(level()).toBeCloseTo(0.1);
    expect(audio.paused).toBe(false);
    expect(player.state().status).toBe("live");
    expect(player.state().volume).toBe(70);
    expect(saved.get("local.volume")).toBe(70);
    recording(true);
    recording(false);
    advance(1500);
    expect(level()).toBeCloseTo(0.4);
    recording(false);
    advance(1500);
    expect(level()).toBeCloseTo(0.7);
    expect(player.state().status).toBe("live");
    player.setVolume(25);
    recording(true);
    expect(level()).toBeCloseTo(0.05);
    recording(false);
    advance(3000);
    expect(level()).toBeCloseTo(0.25);
  },
);

test("recording interrupts restoration; user volume and mute override an in-flight fade", async () => {
  const player = harness();
  await player.play();
  recording(true);
  recording(false);
  advance(1500);
  expect(audio.volume).toBeCloseTo(0.4);
  recording(true);
  advance(3000);
  expect(audio.volume).toBeCloseTo(0.1);
  player.setVolume(30);
  expect(audio.volume).toBeCloseTo(0.06);
  recording(false);
  advance(500);
  player.mute();
  advance(3000);
  expect(audio.volume).toBe(0);
  expect(player.state().volume).toBe(0);
  player.mute();
  expect(audio.volume).toBeCloseTo(0.3);
  recording(true);
  recording(false);
  advance(500);
  player.setVolume(45);
  advance(3000);
  expect(audio.volume).toBeCloseTo(0.45);
  expect(saved.get("local.volume")).toBe(45);
});

test("station replacement stays ducked; finishing dictation cannot resume an intentional pause", async () => {
  const player = harness();
  await player.play();
  recording(true);
  player.next();
  await Promise.resolve();
  expect(player.state().station.id).toBe(PRESETS[1]?.id);
  expect(audio.volume).toBeCloseTo(0.1);
  expect(audio.paused).toBe(false);
  player.stop();
  recording(false);
  advance(3000);
  expect(player.state().status).toBe("paused");
  expect(audio).toMatchObject({ paused: true });
});

function paste(target: EventTarget) {
  const event = new Event("paste");
  Object.defineProperty(event, "target", { value: target });
  document.dispatchEvent(event);
}

test("a paste into a field resumes a stream paused from outside, never the radio's own pause", async () => {
  const player = harness();
  await player.play();
  const element = audio;
  element.pause();
  expect(player.state().status).toBe("paused");
  paste(new FakeElement());
  expect(element.paused).toBe(true);
  paste(new FakeTextArea());
  await Promise.resolve();
  expect(element.paused).toBe(false);
  expect(player.state().status).toBe("live");

  player.toggle();
  expect(player.state().status).toBe("paused");
  paste(new FakeTextArea());
  await Promise.resolve();
  expect(element.paused).toBe(true);
  expect(player.state().status).toBe("paused");
});

test("playing in another window stops this one; volume, favourites and station persist", async () => {
  const here = harness();
  const there = harness();
  await here.play();
  expect(here.state().status).toBe("live");
  await there.play(PRESETS[2]);
  expect(here.state().status).toBe("elsewhere");
  expect(saved.get("local.station")).toEqual(PRESETS[2]);

  here.favorite(PRESETS[3]!);
  here.favorite({ ...PRESETS[3]!, id: "same-url" });
  expect(here.state().favorites).toEqual([]);
  here.favorite(PRESETS[3]!);
  expect(saved.get("local.favorites")).toEqual([PRESETS[3]]);
  expect(harness().state().favorites).toEqual([PRESETS[3]]);
  expect(harness().state().station).toEqual(PRESETS[2]);
});

test("a stream that never starts fails after fifteen seconds", async () => {
  const player = harness();
  vi.spyOn(FakeAudio.prototype, "play").mockImplementation(async () => {});
  await player.play();
  expect(player.state().status).toBe("connecting");
  vi.advanceTimersByTime(15_000);
  expect(player.state().status).toBe("error");
});
