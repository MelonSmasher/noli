import { expect, test } from 'bun:test';
import { createPlayer } from './player';
type PlaybackCall = { id: string; revision: number; control: { action: string } };
type PlaybackStatus = { payload: { id: string; revision: number; status: string } };

// Real createPlayer + native bridge/consumer, with controlled command completion.
// Delayed reads expose cancellation/visibility races without real-time sleeps.
test('visibility cancels only sampling, resumes current samples and preserves failure/audio isolation', async () => {
  const names = ['window', 'document', 'navigator', 'BroadcastChannel', 'isTauri'];
  const originals = names.map(name => [name, Object.getOwnPropertyDescriptor(globalThis, name)] as const);
  const callbacks = new Map<number, (event: PlaybackStatus) => void>();
  const reads: { id: string; resolve: (buffer: ArrayBuffer) => void }[] = [];
  const controls: PlaybackCall[] = [];
  let callbackId = 0, clock = 0;
  const oldNow = performance.now;
  performance.now = () => clock;
  const invoke = async (command: string, args: { id: string } & Partial<PlaybackCall>) => {
    if (command === 'plugin:event|listen') return 1;
    if (command === 'radio_playback_control') {
      if (args.control && args.revision !== undefined) controls.push({ id: args.id, revision: args.revision, control: args.control });
      return;
    }
    if (command === 'radio_samples_read') return new Promise<ArrayBuffer>(resolve => reads.push({ id: args.id, resolve }));
    if (command === 'radio_samples_stop') {
      for (const read of reads.filter(read => read.id === args.id)) read.resolve(frame(4));
    }
  };
  const window = Object.assign(new EventTarget(), { isTauri: true,
    __TAURI_INTERNALS__: { invoke, transformCallback(fn: (event: PlaybackStatus) => void) { callbacks.set(++callbackId, fn); return callbackId; }, unregisterCallback() {} },
    __TAURI_EVENT_PLUGIN_INTERNALS__: { unregisterListener() {} },
  });
  Object.defineProperty(globalThis, 'isTauri', { configurable: true, value: true });
  Object.defineProperty(globalThis, 'window', { configurable: true, value: window });
  Object.defineProperty(globalThis, 'document', { configurable: true, value: new EventTarget() });
  Object.defineProperty(globalThis, 'navigator', { configurable: true, value: { userAgent: 'AppleWebKit' } });
  Object.defineProperty(globalThis, 'BroadcastChannel', { configurable: true, value: class { postMessage() {} close() {} } });
  let dispose = () => {};
  const drain = async () => { for (let index = 0; index < 20; index++) await Promise.resolve(); };
  try {
    const player = createPlayer({ storage: { get: (_: string, fallback: unknown) => fallback, set() {} }, onDispose(fn: () => void) { dispose = fn; } });
    await player.play(); await drain();
    const start = controls.find(control => control.control.action === 'start');
    if (!start) throw new Error('Playback start missing');
    callbacks.get(1)!({ payload: { id: start.id, revision: start.revision, status: 'live' } });
    await drain();
    reads.at(-1)!.resolve(frame(1)); await drain();
    expect(player.sampleFreshness.get()).toBe('fresh');
    clock = 500; player.waveform(12);
    expect(player.sampleFreshness.get()).toBe('fresh');
    expect(player.meterMode.get()).toBe('levels'); // Native presentation does not flip per sample.
    clock = 800; player.refreshSampleFreshness();
    expect(player.sampleFreshness.get()).toBe('stale');
    const controlCount = controls.length;
    player.setVisualizationVisible(false); await drain();
    expect(player.status.get()).toBe('live');
    expect(player.sampleFreshness.get()).toBe('suspended');
    expect(controls.length).toBe(controlCount);
    player.setVisualizationVisible(true); await drain();
    expect(player.sampleFreshness.get()).toBe('waiting');
    reads.at(-1)!.resolve(frame(1)); await drain();
    expect(player.sampleFreshness.get()).toBe('fresh');
    const previousRead = reads.at(-1)!;
    player.setVisualizationVisible(false);
    player.setVisualizationVisible(true);
    player.setVisualizationVisible(false);
    player.setVisualizationVisible(true);
    await drain();
    expect(player.sampleFreshness.get()).toBe('waiting');
    previousRead.resolve(frame(1)); await drain();
    expect(player.sampleFreshness.get()).toBe('waiting');
    reads.at(-1)!.resolve(frame(1)); await drain();
    expect(player.sampleFreshness.get()).toBe('fresh');
    reads.at(-1)!.resolve(frame(3)); await drain();
    expect(player.sampleFreshness.get()).toBe('unavailable');
    expect(player.samplingError.get()).toBe('Decoder failed');
    expect(player.status.get()).toBe('live');
    expect(controls.length).toBe(controlCount);
  } finally {
    dispose(); await drain(); performance.now = oldNow;
    for (const [name, descriptor] of originals) { if (descriptor) Object.defineProperty(globalThis, name, descriptor); else Reflect.deleteProperty(globalThis, name); }
  }
});

function frame(kind: number) {
  const message = kind === 3 ? new TextEncoder().encode('Decoder failed') : new Uint8Array();
  const buffer = new ArrayBuffer(40 + (kind === 1 ? 8192 : message.length));
  const view = new DataView(buffer);
  view.setUint32(0, 0x314c4f4e, true); view.setUint32(4, kind, true);
  if (kind === 1) { view.setUint32(8, 48000, true); view.setUint32(12, 2048, true); new Float32Array(buffer, 40).fill(.25); }
  else new Uint8Array(buffer, 40).set(message);
  return buffer;
}
