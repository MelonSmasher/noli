/// <reference types="bun" />
import { expect, test } from 'bun:test';
import { readFileSync } from 'node:fs';
import { runInNewContext } from 'node:vm';

const source = readFileSync(new URL('../../../static/radio-player.js', import.meta.url), 'utf8');
function required<T>(value: T | null | undefined): T {
  if (value === null || value === undefined) throw new Error('Missing expected playback state');
  return value;
}
type PlaybackStatus = { id: string; revision: number; status: string };
type Control = { action: 'start'; url: string; volume: number } | { action: 'stop' | 'resume' } | { action: 'volume'; volume: number };
type PlaybackWindow = {
  __TAURI_INTERNALS__: { invoke(command: string, args?: { event: PlaybackStatus }): Promise<void> };
  noliRadioControl(envelope: { id: string; revision: number; control: Control }): void;
  noliRadioShutdown(): void;
};
function harness() {
  const events: PlaybackStatus[] = [];
  const elements: Audio[] = [];
  class Audio {
    volume = 1; src = ''; paused = true; ended = false;
    onplaying: (() => void) | null = null; onpause: (() => void) | null = null;
    onwaiting = null; onerror = null; onended = null;
    constructor() { elements.push(this); }
    play() { this.paused = false; return Promise.resolve(); }
    pause() { this.paused = true; this.onpause?.(); }
    removeAttribute() { this.src = ''; }
    load() {}
  }
  const globals = { __TAURI_INTERNALS__: { invoke: async (command: string, args?: { event: PlaybackStatus }) => { if (command === 'radio_playback_status' && args) events.push(args.event); } } };
  runInNewContext(source, { window: globals, Audio, document: { body: { replaceChildren() {} } }, setTimeout: () => 1, clearTimeout() {} });
  // The executed local script installs these two functions on its own window.
  const window = globals as unknown as PlaybackWindow;
  const control = (revision: number, value: Control, id = 'owner') => window.noliRadioControl({ id, revision, control: value });
  return { control, events, elements, shutdown: window.noliRadioShutdown };
}

test('station replacement rejects stale callbacks and stale lifecycle commands', () => {
  const h = harness();
  h.control(1, { action: 'start', url: 'https://radio.test/one', volume: .7 });
  const old = required(h.elements[0]);
  const latePlaying = required(old.onplaying);
  h.control(2, { action: 'start', url: 'https://radio.test/two', volume: .2 });
  const current = required(h.elements[1]);
  latePlaying();
  expect(h.events.some(x => x.status === 'live')).toBe(false);
  h.control(1, { action: 'stop' });
  expect(current.paused).toBe(false);
  required(current.onplaying)();
  expect(h.events.at(-1)).toEqual({ id: 'owner', revision: 2, status: 'live' });
  expect(old.src).toBe('');
});

test('volume preserves playback identity; external pause can resume but stop destroys the stream', () => {
  const h = harness();
  h.control(1, { action: 'start', url: 'https://radio.test/one', volume: .7 });
  const audio = required(h.elements[0]);
  required(audio.onplaying)();
  h.control(1, { action: 'volume', volume: .1 });
  expect(audio.volume).toBe(.1);
  expect(audio.src).toBe('https://radio.test/one');
  audio.pause();
  expect(required(h.events.at(-1)).status).toBe('paused');
  h.control(2, { action: 'resume' });
  expect(audio.paused).toBe(false);
  required(audio.onplaying)();
  expect(h.events.at(-1)).toEqual({ id: 'owner', revision: 2, status: 'live' });
  h.control(3, { action: 'stop' });
  expect(audio.src).toBe('');
  expect(audio.paused).toBe(true);
  h.control(4, { action: 'resume' });
  expect(required(h.events.at(-1)).status).toBe('error');
});

test('a different owner supersedes playback and cannot be stopped by the previous owner', () => {
  const h = harness();
  h.control(5, { action: 'start', url: 'https://radio.test/one', volume: .7 });
  h.control(1, { action: 'start', url: 'https://radio.test/two', volume: .2 }, 'other');
  h.control(6, { action: 'stop' });
  const current = required(h.elements[1]);
  expect(current.paused).toBe(false);
  required(current.onplaying)();
  expect(h.events.at(-1)).toEqual({ id: 'other', revision: 1, status: 'live' });
  h.shutdown();
  expect(current.paused).toBe(true);
});
