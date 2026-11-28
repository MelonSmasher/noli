import { expect, test } from "bun:test";
import { encodeBase64 } from "./base64";

// The desktop previously encoded captured binary files with `btoa`; the bytes on the wire must not change.
function viaBtoa(bytes: Uint8Array): string {
  let raw = "";
  for (const byte of bytes) raw += String.fromCharCode(byte);
  return btoa(raw);
}

test("every padding remainder and every byte value matches btoa", () => {
  const all = Uint8Array.from({ length: 256 }, (_, index) => index);
  for (let length = 0; length <= all.length; length++) expect(encodeBase64(all.subarray(0, length))).toBe(viaBtoa(all.subarray(0, length)));
  expect(encodeBase64(all.reverse())).toBe(viaBtoa(all));
});

test("RFC 4648 test vectors", () => {
  const encode = (text: string) => encodeBase64(new TextEncoder().encode(text));
  expect(["", "f", "fo", "foo", "foob", "fooba", "foobar"].map(encode)).toEqual(["", "Zg==", "Zm8=", "Zm9v", "Zm9vYg==", "Zm9vYmE=", "Zm9vYmFy"]);
});

test("large pseudo-random input round-trips through atob", () => {
  let seed = 7;
  const bytes = Uint8Array.from({ length: 90 * 1024 + 2 }, () => (seed = seed * 1103515245 + 12345 >>> 0) >>> 24);
  const encoded = encodeBase64(bytes);
  expect(encoded).toBe(viaBtoa(bytes));
  expect(Uint8Array.from(atob(encoded), char => char.charCodeAt(0))).toEqual(bytes);
});
