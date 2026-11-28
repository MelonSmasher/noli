import { invoke, isTauri } from '@tauri-apps/api/core';

export const SAMPLE_JITTER_MS = 750;
const HEADER_BYTES = 40;
const littleEndian = new Uint8Array(new Uint32Array([1]).buffer)[0] === 1;

type SampleEvent =
  | { type: 'samples'; samples: Float32Array; sampleRate: number; age: number; sequence: bigint }
  | { type: 'ended' | 'stopped' }
  | { type: 'error'; message: string };

/** Version 1: aligned 40-byte LE header, f32 LE PCM or UTF-8 terminal error. */
export function decodeSampleEvent(buffer: ArrayBuffer, roundTripMs: number): SampleEvent {
  if (!(buffer instanceof ArrayBuffer) || buffer.byteLength < HEADER_BYTES) throw new Error('Invalid radio sample envelope.');
  const header = new DataView(buffer);
  if (header.getUint32(0, true) !== 0x314c4f4e) throw new Error('Unsupported radio sample envelope.');
  const kind = header.getUint32(4, true);
  const rate = header.getUint32(8, true), count = header.getUint32(12, true);
  const age = header.getFloat64(16, true), waited = header.getFloat64(24, true);
  if (!Number.isFinite(age) || age < 0 || !Number.isFinite(waited) || waited < 0) throw new Error('Invalid radio sample age.');
  if (kind === 1) {
    if (rate < 8000 || rate > 384000 || count === 0 || count > 96000 || buffer.byteLength !== HEADER_BYTES + count * 4) throw new Error('Invalid radio PCM envelope.');
    const samples = littleEndian ? new Float32Array(buffer, HEADER_BYTES, count) : Float32Array.from({ length: count }, (_, index) => header.getFloat32(HEADER_BYTES + index * 4, true));
    return { type: 'samples', samples, sampleRate: rate, age: age + Math.max(0, roundTripMs - waited), sequence: header.getBigUint64(32, true) };
  }
  if (rate !== 0 || count !== 0) throw new Error('Invalid radio terminal envelope.');
  if (kind === 3 && buffer.byteLength <= HEADER_BYTES + 4096) return { type: 'error', message: new TextDecoder('utf-8', { fatal: true }).decode(new Uint8Array(buffer, HEADER_BYTES)) };
  if (buffer.byteLength === HEADER_BYTES && (kind === 2 || kind === 4)) return { type: kind === 2 ? 'ended' : 'stopped' };
  throw new Error('Invalid radio event kind.');
}

export const nativeSamplesAvailable = isTauri;

// One outstanding response and one native latest slot. No autonomous Channel
// queue; stalled consumers discard their late response and pull current PCM.
export async function streamSamples(url: string, signal: AbortSignal, ready: (samples: Float32Array, rate: number, age: number) => void): Promise<void> {
  signal.throwIfAborted();
  const id = crypto.randomUUID();
  const stop = () => invoke('radio_samples_stop', { id }).catch(() => {});
  const abort = () => { void stop(); };
  signal.addEventListener('abort', abort, { once: true });
  try {
    await invoke('radio_samples_start', { id, url });
    signal.throwIfAborted();
    while (!signal.aborted) {
      const started = performance.now();
      const buffer = await invoke<ArrayBuffer>('radio_samples_read', { id });
      signal.throwIfAborted();
      const event = decodeSampleEvent(buffer, performance.now() - started);
      if (event.type === 'samples') {
        if (event.age <= SAMPLE_JITTER_MS) ready(event.samples, event.sampleRate, event.age);
      } else if (event.type === 'error') throw new Error(event.message);
      else return;
    }
  } finally {
    signal.removeEventListener('abort', abort);
    // Stop again after start/read resolves: cancellation can race registration.
    await stop();
  }
}
