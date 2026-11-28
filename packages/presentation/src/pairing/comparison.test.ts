import { expect, test } from "bun:test";
import shared from "../__fixtures__/pairing/comparison-vectors.json";
import { COMPARISON_EMOJI_COUNT, SAS_EMOJI, comparisonEmoji } from "./comparison";

// The same file noli-server's `mesh_comparison` tests read with include_str!.

test("the table is the Matrix SAS emoji table, in index order", () => {
  expect(SAS_EMOJI.map(({ index, emoji, name }) => ({ index, emoji, name }))).toEqual(shared.table);
  expect(new Set(SAS_EMOJI.map(row => row.emoji)).size).toBe(64);
  expect(new Set(SAS_EMOJI.map(row => row.name)).size).toBe(64);
  expect(Object.isFrozen(SAS_EMOJI) && SAS_EMOJI.every(Object.isFrozen)).toBe(true);
});

test("every shared vector maps to its 11 expected emoji", () => {
  expect(shared.vectors.length).toBeGreaterThanOrEqual(8);
  for (const { code, indices } of shared.vectors) {
    expect(indices).toHaveLength(COMPARISON_EMOJI_COUNT);
    const emoji = comparisonEmoji(code);
    expect(emoji.map(row => row.index)).toEqual(indices);
    expect(emoji.map(({ emoji, name }) => ({ emoji, name }))).toEqual(indices.map(index => ({ emoji: SAS_EMOJI[index]!.emoji, name: SAS_EMOJI[index]!.name })));
  }
});

test("the vectors cover all-zero, all-one and every group boundary", () => {
  const byCode = new Map(shared.vectors.map(vector => [vector.code, vector.indices]));
  expect(byCode.get("0000-0000-0000-0000")).toEqual(Array(11).fill(0));
  expect(byCode.get("ffff-ffff-ffff-ffff")).toEqual([...Array(10).fill(63), 15]);
  // The top bit, the first and second 6-bit groups, the last 6-bit group and the 4-bit tail.
  expect(byCode.get("8000-0000-0000-0000")![0]).toBe(32);
  expect(byCode.get("03f0-0000-0000-0000")!.slice(0, 2)).toEqual([0, 63]);
  expect(byCode.get("0000-0000-0000-0010")!.slice(9)).toEqual([1, 0]);
  expect(byCode.get("0000-0000-0000-0001")![10]).toBe(1);
});

test("one flipped bit always changes exactly one emoji", () => {
  for (let bit = 0; bit < 64; bit++) {
    const flipped = (BigInt(1) << BigInt(63 - bit)).toString(16).padStart(16, "0");
    const code = flipped.match(/.{4}/g)!.join("-");
    const changed = comparisonEmoji(code).map((row, position) => row.index === 0 ? -1 : position).filter(position => position >= 0);
    expect(changed).toEqual([Math.min(10, Math.floor(bit / 6))]);
  }
});

test("anything but the exact lowercase form throws", () => {
  expect(shared.invalid.length).toBeGreaterThan(0);
  for (const code of shared.invalid) expect(() => comparisonEmoji(code)).toThrow("lowercase xxxx-xxxx-xxxx-xxxx");
  for (const value of [null, undefined, 0, {}] as unknown[]) expect(() => comparisonEmoji(value as string)).toThrow();
});
