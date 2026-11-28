/// <reference types="bun" />
import { expect, test } from 'bun:test';
import { createDesktopPlayback } from './playback';

test('rapid switches retain only the winning pending station and reject old statuses', async () => {
  const previous = Object.getOwnPropertyDescriptor(globalThis, 'window');
  const callbacks = new Map<number, (value: unknown) => void>();
  let callbackId = 0;
  const first = Promise.withResolvers<void>();
  const second = Promise.withResolvers<void>();
  const stopped = Promise.withResolvers<void>();
  const release = Promise.withResolvers<void>();
  const calls: { id: string; revision: number; control: { action: string; url?: string; volume?: number } }[] = [];
  const states: string[] = [];
  const invoke = async (command: string, args: Record<string, unknown>) => {
    if (command === 'plugin:event|listen') return 1;
    if (command === 'radio_playback_control') {
      const call = args as unknown as (typeof calls)[number]; // Controlled local Tauri stub receives the bridge's typed envelope.
      calls.push(call);
      if (calls.length === 1) { first.resolve(); await release.promise; }
      else if (call.control.action === 'stop') stopped.resolve();
      else second.resolve();
    }
  };
  Object.defineProperty(globalThis, 'window', { configurable: true, value: {
    __TAURI_INTERNALS__: { invoke, transformCallback(callback: (value: unknown) => void) { callbacks.set(++callbackId, callback); return callbackId; }, unregisterCallback() {} },
    __TAURI_EVENT_PLUGIN_INTERNALS__: { unregisterListener() {} },
  } });
  try {
    const playback = createDesktopPlayback(value => states.push(value));
    playback.start('https://radio.test/one', .7);
    await first.promise;
    const firstCall = calls[0];
    if (!firstCall) throw new Error('First playback command not observed');
    playback.start('https://radio.test/two', .7);
    playback.start('https://radio.test/three', .7);
    playback.volume(.1);
    callbacks.get(1)?.({ payload: { id: firstCall.id, revision: firstCall.revision, status: 'live' } });
    expect(states).toEqual([]);
    release.resolve();
    await second.promise;
    expect(calls.map(call => call.control.url)).toEqual(['https://radio.test/one', 'https://radio.test/three']);
    const winningCall = calls[1];
    if (!winningCall) throw new Error('Winning playback command not observed');
    expect(winningCall.control.volume).toBe(.1);
    callbacks.get(1)?.({ payload: { id: winningCall.id, revision: winningCall.revision, status: 'live' } });
    expect(states).toEqual(['live']);
    playback.dispose();
    await stopped.promise;
    expect(calls.at(-1)?.control.action).toBe('stop');
  } finally {
    if (previous) Object.defineProperty(globalThis, 'window', previous);
    else Reflect.deleteProperty(globalThis, 'window');
  }
});

test('missing audio output ends the main-window deadline and retry rejects a late diagnosis', async () => {
  const names = ['window', 'setTimeout', 'clearTimeout'] as const;
  const originals = names.map(name => [name, Object.getOwnPropertyDescriptor(globalThis, name)] as const);
  const timers = new Map<number, { callback: () => void | Promise<void>; delay: number }>();
  let timerId = 0, callbackId = 0;
  const callbacks = new Map<number, (value: unknown) => void>();
  const calls: { id: string; revision: number; control: { action: string } }[] = [];
  const accepted = [Promise.withResolvers<void>(), Promise.withResolvers<void>(), Promise.withResolvers<void>()];
  const delayed = Promise.withResolvers<string>();
  const stopped = Promise.withResolvers<void>();
  let diagnoses = 0;
  const states: string[] = [];
  Object.defineProperty(globalThis, 'setTimeout', { configurable: true, value: (callback: () => void | Promise<void>, delay: number) => { timers.set(++timerId, { callback, delay }); return timerId; } });
  Object.defineProperty(globalThis, 'clearTimeout', { configurable: true, value: (id: number) => timers.delete(id) });
  Object.defineProperty(globalThis, 'window', { configurable: true, value: {
    __TAURI_INTERNALS__: {
      async invoke(command: string, args: Record<string, unknown>) {
        if (command === 'plugin:event|listen') return 1;
        if (command === 'radio_playback_timeout') return ++diagnoses === 1 ? 'audio-unavailable' : delayed.promise;
        if (command === 'radio_playback_control') {
          // The test receives only envelopes produced by createDesktopPlayback.
          const call = args as unknown as (typeof calls)[number];
          calls.push(call); accepted[calls.length - 1]?.resolve();
          if (call.control.action === 'stop') stopped.resolve();
        }
      },
      transformCallback(callback: (value: unknown) => void) { callbacks.set(++callbackId, callback); return callbackId; },
      unregisterCallback() {},
    },
    __TAURI_EVENT_PLUGIN_INTERNALS__: { unregisterListener() {} },
  } });
  try {
    const playback = createDesktopPlayback(value => states.push(value));
    playback.start('https://radio.test/one', 0);
    await accepted[0]!.promise;
    const first = timers.values().next().value;
    if (!first) throw new Error('Missing startup deadline');
    expect(first.delay).toBe(15_000);
    const current = calls[0]!;
    callbacks.get(1)?.({ payload: { id: current.id, revision: current.revision, status: 'connecting' } });
    expect(timers.size).toBe(1); // Waiting events cannot keep extending startup.
    await first.callback();
    expect(states).toEqual(['connecting', 'audio-unavailable']);
    playback.start('https://radio.test/one', 0);
    await accepted[1]!.promise;
    const second = timers.values().next().value;
    if (!second) throw new Error('Retry did not arm a fresh deadline');
    const pendingDiagnosis = second.callback();
    playback.start('https://radio.test/two', 0);
    await accepted[2]!.promise;
    const winner = calls[2]!;
    callbacks.get(1)?.({ payload: { id: winner.id, revision: winner.revision, status: 'live' } });
    delayed.resolve('audio-unavailable');
    await pendingDiagnosis;
    expect(states).toEqual(['connecting', 'audio-unavailable', 'live']);
    expect(timers.size).toBe(0);
    playback.dispose();
    await stopped.promise;
  } finally {
    for (const [name, original] of originals) {
      if (original) Object.defineProperty(globalThis, name, original);
      else Reflect.deleteProperty(globalThis, name);
    }
  }
});
