const ALPHABET = "ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";

/** Standard padded base64 (RFC 4648 §4), byte-for-byte what `btoa` gives for the same bytes. */
export function encodeBase64(bytes: Uint8Array): string {
  let out = "";
  let index = 0;
  for (; index + 2 < bytes.length; index += 3) {
    const word = bytes[index]! << 16 | bytes[index + 1]! << 8 | bytes[index + 2]!;
    out += ALPHABET[word >> 18 & 63]! + ALPHABET[word >> 12 & 63]! + ALPHABET[word >> 6 & 63]! + ALPHABET[word & 63]!;
  }
  const rest = bytes.length - index;
  if (rest === 1) {
    const word = bytes[index]! << 16;
    out += `${ALPHABET[word >> 18 & 63]!}${ALPHABET[word >> 12 & 63]!}==`;
  } else if (rest === 2) {
    const word = bytes[index]! << 16 | bytes[index + 1]! << 8;
    out += `${ALPHABET[word >> 18 & 63]!}${ALPHABET[word >> 12 & 63]!}${ALPHABET[word >> 6 & 63]!}=`;
  }
  return out;
}
