import { useAtomValue } from "@effect/atom-react";
import * as Schema from "effect/Schema";
import { Atom, type AtomRegistry } from "effect/reactivity";
import { useEffect } from "react";

import {
  readLocalStorageValue,
  subscribeLocalStorageKey,
  useLocalStorage,
} from "~/hooks/useLocalStorage";
import { appAtomRegistry } from "~/rpc/atomRegistry";

import type { RadioStorage } from "./core";
import {
  createPlayer,
  type RadioPlayer,
  type RadioPlayerContext,
  type RadioPlayerState,
} from "./player";

const RADIO_ENABLED_KEY = "noli.radio.enabled";

/** Device-local radio preferences under `noli.radio.*`. */
export const radioStorage: RadioStorage = {
  get(key, fallback) {
    try {
      const stored: unknown = JSON.parse(localStorage.getItem(`noli.radio.${key}`) ?? "null");
      return stored ?? fallback;
    } catch {
      return fallback;
    }
  },
  set(key, value) {
    try {
      localStorage.setItem(`noli.radio.${key}`, JSON.stringify(value));
    } catch {
      // Private or full storage still plays; the choice is just not remembered.
    }
  },
};

export type RadioView = { readonly player: RadioPlayer; readonly state: RadioPlayerState };

/**
 * The window's one radio player. It lives here, not in the sidebar button, so playback survives
 * the sidebar unmounting (the mobile sheet), and it follows the setting from any tab.
 */
export function createRadio(
  registry: AtomRegistry.AtomRegistry,
  create: (context: RadioPlayerContext) => RadioPlayer = createPlayer,
) {
  const atom = Atom.make<RadioView | null>(null).pipe(Atom.keepAlive, Atom.withLabel("radio"));
  let player: RadioPlayer | null = null;
  let unsubscribe: (() => void) | null = null;
  const sync = () => {
    const enabled = readLocalStorageValue(RADIO_ENABLED_KEY, false, Schema.Boolean);
    if (enabled === (player !== null)) return;
    if (player) {
      player.dispose();
      player = null;
      registry.set(atom, null);
      return;
    }
    const created = create({
      storage: radioStorage,
      onChange: (state) => registry.set(atom, { player: created, state }),
    });
    player = created;
    registry.set(atom, { player: created, state: created.state() });
  };
  return {
    atom,
    start() {
      if (unsubscribe) return;
      unsubscribe = subscribeLocalStorageKey(RADIO_ENABLED_KEY, sync);
      sync();
    },
    stop() {
      unsubscribe?.();
      unsubscribe = null;
      player?.dispose();
      player = null;
      registry.set(atom, null);
    },
  };
}

const radio = createRadio(appAtomRegistry);

/** The radio while it is enabled on this device, else null. */
export function useRadio(): RadioView | null {
  // oxlint-disable-next-line noli/no-unreasoned-state-sync -- follows the device setting from the first radio button on; playback outlives the button
  useEffect(radio.start, []);
  return useAtomValue(radio.atom);
}

export function useRadioEnabled() {
  return useLocalStorage(RADIO_ENABLED_KEY, false, Schema.Boolean);
}
