import { afterEach, beforeEach, expect, test, vi } from "vite-plus/test";

import { PRESETS } from "./core";
import { DICTATION_RECORDING_EVENT } from "./dictation";
import { createPlayer, type RadioPlayer } from "./player";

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

/** Plays scheduled ramps on the fake clock; a direct `value` write would step the gain. */
class FakeParam {
  events: { at: number; value: number; ramp: boolean }[] = [];
  steps = 0;
  get value() {
    const time = now / 1000;
    let last = { at: 0, value: 1 };
    for (const event of this.events) {
      if (event.at <= time) last = event;
      else if (event.ramp)
        return last.value + ((event.value - last.value) * (time - last.at)) / (event.at - last.at);
      else break;
    }
    return last.value;
  }
  set value(value: number) {
    this.steps++;
    this.events = [{ at: 0, value, ramp: false }];
  }
  cancelScheduledValues(at: number) {
    this.events = this.events.filter((event) => event.at < at);
  }
  setValueAtTime(value: number, at: number) {
    this.events.push({ at, value, ramp: false });
  }
  linearRampToValueAtTime(value: number, at: number) {
    this.events.push({ at, value, ramp: true });
  }
}

let audio: FakeAudio;
let gain: FakeParam;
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
      get currentTime() {
        return now / 1000;
      }
      createAnalyser() {
        return { ...node(), fftSize: 0, getFloatTimeDomainData() {} };
      }
      createMediaElementSource() {
        return node();
      }
      createGain() {
        gain = new FakeParam();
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
  for (let elapsed = 0; elapsed < milliseconds; elapsed += 4) {
    now += 4;
    vi.advanceTimersByTime(4);
  }
}

test.each([
  { output: "media element", metered: false },
  { output: "Web Audio", metered: true },
])(
  "$output: capped ducking ramps down, keeps playback live and fades back over three seconds",
  async ({ metered }) => {
    const player = harness(metered);
    await player.play();
    expect(player.state().meterMode).toBe(metered ? "levels" : "activity");
    const level = () => (metered ? gain.value : audio.volume);
    expect(level()).toBeCloseTo(0.7);
    recording(true);
    expect(level()).toBeCloseTo(0.7);
    advance(75);
    expect(level()).toBeCloseTo(0.4, 1);
    advance(75);
    expect(level()).toBeCloseTo(0.1);
    expect(audio.paused).toBe(false);
    expect(player.state().status).toBe("live");
    expect(player.state().volume).toBe(70);
    expect(saved.get("local.volume")).toBe(70);
    recording(true);
    recording(false);
    advance(1500);
    expect(level()).toBeCloseTo(0.4, 1);
    // A duck mid-restore starts from where the restore reached, not from either end.
    recording(true);
    expect(level()).toBeCloseTo(0.4, 1);
    advance(150);
    expect(level()).toBeCloseTo(0.1);
    recording(false);
    advance(1500);
    recording(false);
    advance(1500);
    expect(level()).toBeCloseTo(0.7);
    expect(player.state().status).toBe("live");
    player.setVolume(25);
    advance(40);
    recording(true);
    advance(150);
    expect(level()).toBeCloseTo(0.05);
    recording(false);
    advance(3000);
    expect(level()).toBeCloseTo(0.25);
    if (metered) expect(gain.steps).toBe(0);
  },
);

test("recording interrupts restoration; user volume and mute override an in-flight fade", async () => {
  const player = harness();
  await player.play();
  recording(true);
  advance(150);
  recording(false);
  advance(1500);
  expect(audio.volume).toBeCloseTo(0.4, 1);
  recording(true);
  advance(3000);
  expect(audio.volume).toBeCloseTo(0.1);
  player.setVolume(30);
  advance(40);
  expect(audio.volume).toBeCloseTo(0.06);
  recording(false);
  advance(500);
  player.mute();
  advance(3000);
  expect(audio.volume).toBe(0);
  expect(player.state().volume).toBe(0);
  player.mute();
  advance(40);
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
  advance(150);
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
