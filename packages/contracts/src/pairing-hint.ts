// The pairing hint a Noli desktop or `noli-server mesh hint` shows as a QR
// code (noli#27), and the strict decoder a scanner uses for it.
//
// A hint names one server so a phone can preselect it among the servers its
// own discovery found. It is not a credential and never pairs: the phone
// preselects only a discovered server that proved the hint's key, then the
// usual comparison runs (both devices show the same emoji, the server's host
// approves, the phone confirms). Its name is a label, never identity.
//
// The producer is crates/noli-mesh/src/pairing_hint.rs; both are tested
// against src/__fixtures__/pairing-hint/vectors.json.

import type { PairingHint } from "./generated/client-api";

/** The hint format this decoder accepts. */
export const PAIRING_HINT_VERSION = 1;
/** The largest payload accepted, in UTF-8 bytes. Valid hints are at most about 450. */
export const PAIRING_HINT_MAX_BYTES = 512;
/** How long a hint stays valid after it is made. */
export const PAIRING_HINT_LIFETIME_MS = 10 * 60 * 1000;
/** How far the scanning device's clock may run behind the server's. */
export const PAIRING_HINT_CLOCK_SKEW_MS = 5 * 60 * 1000;
/** Mesh Core's display-name bound, in Unicode code points. */
export const PAIRING_HINT_NAME_MAX_CHARS = 80;

/**
 * Why a scanned code was refused:
 * - `oversized`: more than {@link PAIRING_HINT_MAX_BYTES}.
 * - `not_noli`: not a Noli pairing code at all (a URL, other JSON).
 * - `unknown_version`: a pairing code from a newer Noli; update this app.
 * - `malformed`: claims to be a version-1 hint but breaks its format.
 * - `expired`: older than its expiry; show a new code.
 * - `future`: valid for longer than any hint lives, even allowing
 *   {@link PAIRING_HINT_CLOCK_SKEW_MS}: this device's clock is wrong, or the
 *   code wasn't made by Noli.
 */
export type PairingHintProblem = "oversized" | "not_noli" | "unknown_version" | "malformed" | "expired" | "future";

export type DecodedPairingHint =
  | { readonly ok: true; readonly hint: PairingHint }
  | { readonly ok: false; readonly problem: PairingHintProblem };

const FIELDS = "expires_ms,instance_id,name,noli_pairing_hint";
const FINGERPRINT = /^[0-9a-f]{64}$/;

/** The control characters Mesh Core's `cleanName` removes (Go's `unicode.IsControl`): C0, DEL and C1. */
function isNameControl(codePoint: number): boolean {
  return codePoint <= 0x1f || (codePoint >= 0x7f && codePoint <= 0x9f);
}

/** The whitespace `cleanName` trims (Go's `unicode.IsSpace`). Not JavaScript's `trim()`, which also takes U+FEFF. */
function isNameSpace(codePoint: number): boolean {
  return (codePoint >= 0x09 && codePoint <= 0x0d) || codePoint === 0x20 || codePoint === 0x85 || codePoint === 0xa0 ||
    codePoint === 0x1680 || (codePoint >= 0x2000 && codePoint <= 0x200a) || codePoint === 0x2028 || codePoint === 0x2029 ||
    codePoint === 0x202f || codePoint === 0x205f || codePoint === 0x3000;
}

/**
 * The producer's name rule (`display_name` in crates/noli-mesh/src/pairing_hint.rs),
 * step for step: remove controls, trim spaces, keep 80 code points, trim
 * trailing spaces again, `Noli` when empty. `null` for a lone surrogate, which
 * no producer writes. A hint's name must already be in this form.
 */
function canonicalName(name: string): string | null {
  const points: number[] = [];
  for (const character of name) {
    const codePoint = character.codePointAt(0)!;
    if (codePoint >= 0xd800 && codePoint <= 0xdfff) return null;
    if (!isNameControl(codePoint)) points.push(codePoint);
  }
  let start = 0;
  let end = points.length;
  while (start < end && isNameSpace(points[start]!)) start++;
  while (end > start && isNameSpace(points[end - 1]!)) end--;
  const bounded = points.slice(start, Math.min(end, start + PAIRING_HINT_NAME_MAX_CHARS));
  while (bounded.length > 0 && isNameSpace(bounded[bounded.length - 1]!)) bounded.pop();
  return bounded.length > 0 ? String.fromCodePoint(...bounded) : "Noli";
}

const refuse = (problem: PairingHintProblem): DecodedPairingHint => ({ ok: false, problem });

/**
 * Decodes a scanned QR payload at `nowMs`. Accepts only a complete version-1
 * hint with exactly its four fields, so a code can't smuggle an address, key
 * or command in beside them. The result only says which server the code
 * names; matching it against discovery is the scanner's job.
 */
export function decodePairingHint(text: string, nowMs: number): DecodedPairingHint {
  // UTF-16 length never exceeds UTF-8 length, so this skips encoding huge input.
  if (text.length > PAIRING_HINT_MAX_BYTES || new TextEncoder().encode(text).length > PAIRING_HINT_MAX_BYTES) {
    return refuse("oversized");
  }
  let value: unknown;
  try {
    value = JSON.parse(text);
  } catch {
    return refuse("not_noli");
  }
  if (value === null || typeof value !== "object" || Array.isArray(value) || !Object.hasOwn(value, "noli_pairing_hint")) {
    return refuse("not_noli");
  }
  const record = value as Record<string, unknown>;
  const version = record.noli_pairing_hint;
  if (typeof version !== "number" || !Number.isSafeInteger(version) || version < 1) return refuse("malformed");
  if (version !== PAIRING_HINT_VERSION) return refuse("unknown_version");
  const { instance_id, name, expires_ms } = record;
  if (
    Object.keys(record).sort().join() !== FIELDS ||
    typeof instance_id !== "string" || !FINGERPRINT.test(instance_id) ||
    typeof name !== "string" || canonicalName(name) !== name ||
    typeof expires_ms !== "number" || !Number.isSafeInteger(expires_ms)
  ) {
    return refuse("malformed");
  }
  if (expires_ms <= nowMs) return refuse("expired");
  if (expires_ms > nowMs + PAIRING_HINT_LIFETIME_MS + PAIRING_HINT_CLOCK_SKEW_MS) return refuse("future");
  return { ok: true, hint: { noli_pairing_hint: PAIRING_HINT_VERSION, instance_id, name, expires_ms } };
}
