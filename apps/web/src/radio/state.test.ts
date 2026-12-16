import { AtomRegistry } from "effect/reactivity";
import * as Schema from "effect/Schema";
import { afterEach, beforeEach, expect, test, vi } from "vite-plus/test";

import { writeLocalStorageValue } from "~/hooks/useLocalStorage";

import { PRESETS } from "./core";
import type { RadioPlayer, RadioPlayerContext, RadioPlayerState } from "./player";
import { createRadio } from "./state";

const KEY = "noli.radio.enabled";
let stored: Map<string, string>;

beforeEach(() => {
  stored = new Map();
  vi.stubGlobal(
    "window",
    Object.assign(new EventTarget(), {
      localStorage: {
        getItem: (key: string) => stored.get(key) ?? null,
        setItem: (key: string, value: string) => stored.set(key, value),
        removeItem: (key: string) => stored.delete(key),
      },
    }),
  );
});

afterEach(() => {
  vi.unstubAllGlobals();
});

function players() {
  const made: { context: RadioPlayerContext; disposed: boolean }[] = [];
  const create = (context: RadioPlayerContext): RadioPlayer => {
    const record = { context, disposed: false };
    made.push(record);
    const state: RadioPlayerState = {
      station: PRESETS[0]!,
      favorites: [],
      status: "paused",
      volume: 25,
      meterMode: "levels",
    };
    const ignore = () => {};
    return {
      state: () => state,
      play: async () => {},
      stop: ignore,
      toggle: ignore,
      next: ignore,
      setVolume: ignore,
      mute: ignore,
      favorite: ignore,
      waveform: (columns) => Array.from<number>({ length: columns }).fill(0),
      dispose: () => {
        record.disposed = true;
      },
    };
  };
  return { made, create };
}

const setEnabled = (value: boolean) => writeLocalStorageValue(KEY, value, false, Schema.Boolean);

test("a disabled radio creates no player until the setting turns it on, and turning it off disposes it", () => {
  const registry = AtomRegistry.make();
  const { made, create } = players();
  const radio = createRadio(registry, create);
  radio.start();
  expect(registry.get(radio.atom)).toBeNull();
  expect(made).toHaveLength(0);

  setEnabled(true);
  expect(made).toHaveLength(1);
  expect(registry.get(radio.atom)?.state.status).toBe("paused");

  // Starting again (another radio button mounting) keeps the one player.
  radio.start();
  setEnabled(true);
  expect(made).toHaveLength(1);

  made[0]!.context.onChange({ ...registry.get(radio.atom)!.state, status: "live" });
  expect(registry.get(radio.atom)?.state.status).toBe("live");

  setEnabled(false);
  expect(made[0]!.disposed).toBe(true);
  expect(registry.get(radio.atom)).toBeNull();
  radio.stop();
});

test("the setting changing in another tab reaches this window", () => {
  const registry = AtomRegistry.make();
  const { made, create } = players();
  stored.set(KEY, "true");
  const radio = createRadio(registry, create);
  radio.start();
  expect(made).toHaveLength(1);

  stored.set(KEY, "false");
  window.dispatchEvent(Object.assign(new Event("storage"), { key: KEY }));
  expect(made[0]!.disposed).toBe(true);
  expect(registry.get(radio.atom)).toBeNull();

  radio.stop();
  stored.set(KEY, "true");
  window.dispatchEvent(Object.assign(new Event("storage"), { key: KEY }));
  expect(made).toHaveLength(1);
});
