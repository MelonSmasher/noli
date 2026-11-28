import { expect, test } from 'bun:test';
import { decodeSampleEvent, SAMPLE_JITTER_MS } from './stream-samples';

function envelope(kind: number, samples: number[] = [], age = 0, waited = 0) {
  const buffer = new ArrayBuffer(40 + samples.length * 4);
  const view = new DataView(buffer);
  view.setUint32(0, 0x314c4f4e, true); view.setUint32(4, kind, true);
  view.setUint32(8, kind === 1 ? 48000 : 0, true); view.setUint32(12, samples.length, true);
  view.setFloat64(16, age, true); view.setFloat64(24, waited, true); view.setBigUint64(32, 7n, true);
  samples.forEach((value, index) => view.setFloat32(40 + index * 4, value, true));
  return buffer;
}

test('PCM is a zero-copy view; long-poll waiting does not count as stale delivery', () => {
  const buffer = envelope(1, [-.5, 0, .5], 5, 250);
  const event = decodeSampleEvent(buffer, 260);
  if (event.type !== 'samples') throw new Error('Expected PCM');
  expect([...event.samples]).toEqual([-.5, 0, .5]);
  expect(event.samples.buffer).toBe(buffer);
  expect(event.sampleRate).toBe(48000);
  expect(event.sequence).toBe(7n);
  expect(event.age).toBe(15);
});

test('renderer stalls count towards age while short transport jitter stays tolerated', () => {
  const delayed = decodeSampleEvent(envelope(1, [.25], 10, 240), 2240);
  const jitter = decodeSampleEvent(envelope(1, [.25], 10, 240), 500);
  if (delayed.type !== 'samples' || jitter.type !== 'samples') throw new Error('Expected PCM');
  expect(delayed.age).toBeGreaterThan(SAMPLE_JITTER_MS);
  expect(jitter.age).toBeLessThan(SAMPLE_JITTER_MS);
});

test('terminal errors and ended/stopped remain distinct from PCM', () => {
  expect(decodeSampleEvent(envelope(2), 1)).toEqual({ type: 'ended' });
  expect(decodeSampleEvent(envelope(4), 1)).toEqual({ type: 'stopped' });
  const text = new TextEncoder().encode('Unsupported radio codec.');
  const error = new Uint8Array(40 + text.length);
  error.set(new Uint8Array(envelope(3))); error.set(text, 40);
  expect(decodeSampleEvent(error.buffer, 1)).toEqual({ type: 'error', message: 'Unsupported radio codec.' });
});

test('malformed versions, truncated samples, excessive PCM and invalid age fail explicitly', () => {
  const badVersion = envelope(1, [0]); new DataView(badVersion).setUint32(0, 0, true);
  expect(() => decodeSampleEvent(badVersion, 0)).toThrow('Unsupported');
  expect(() => decodeSampleEvent(envelope(1, [0]).slice(0, 42), 0)).toThrow('PCM');
  expect(() => decodeSampleEvent(envelope(1, [0], NaN), 0)).toThrow('age');
  expect(() => decodeSampleEvent(envelope(5), 0)).toThrow('kind');
  const tooMany = envelope(1, [0]); new DataView(tooMany).setUint32(12, 96001, true);
  expect(() => decodeSampleEvent(tooMany, 0)).toThrow('PCM');
});
