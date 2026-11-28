import { expect, test } from "bun:test";
import { chunkLines, textChunks } from "./large-text";

test("chunks rejoin to the exact text and respect the size bound", () => {
  const text = Array.from({ length: 5000 }, (_, index) => `line ${index} ${"x".repeat(index % 97)}`).join("\n");
  const chunks = textChunks(text, 1024);
  expect(chunks.join("")).toBe(text);
  expect(chunks.every(chunk => chunk.length <= 1024)).toBe(true);
  // Lines this short always leave a newline in a chunk's second half.
  expect(chunks.slice(0, -1).every(chunk => chunk.endsWith("\n"))).toBe(true);
});

test("a line with no newline is split at the bound, never inside a surrogate pair", () => {
  const text = "a" + "😀".repeat(3000);
  const chunks = textChunks(text, 1000);
  expect(chunks.join("")).toBe(text);
  for (const chunk of chunks) {
    expect(chunk.length).toBeLessThanOrEqual(1000);
    const last = chunk.charCodeAt(chunk.length - 1);
    expect(last >= 0xd800 && last <= 0xdbff).toBe(false);
  }
  expect(textChunks("0123456789abcdef".repeat(4096), 16384)).toHaveLength(4);
});

test("appending text keeps every earlier chunk and changes only the tail", () => {
  const full = Array.from({ length: 20000 }, (_, index) => (index % 13 ? "word " : "\n")).join("");
  let previous = textChunks("", 512);
  for (let length = 0; length <= full.length; length += 1777) {
    const next = textChunks(full.slice(0, length), 512);
    // All but the last earlier chunk survive unchanged.
    expect(next.slice(0, previous.length - 1)).toEqual(previous.slice(0, -1));
    previous = next;
  }
});

test("estimated lines follow source lines, wrapping only when columns are given", () => {
  expect(chunkLines("", null)).toBe(0);
  expect(chunkLines("abc", null)).toBe(1);
  expect(chunkLines("abc\n", null)).toBe(1);
  expect(chunkLines("abc\n\nd", null)).toBe(3);
  expect(chunkLines("x".repeat(250), 100)).toBe(3);
  expect(chunkLines(`${"x".repeat(250)}\n\n${"y".repeat(100)}\n`, 100)).toBe(5);
});
