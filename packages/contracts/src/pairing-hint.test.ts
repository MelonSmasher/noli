import { describe, expect, test } from "bun:test";
import { readFileSync } from "node:fs";
import vectors from "./__fixtures__/pairing-hint/vectors.json";
import {
  decodePairingHint,
  PAIRING_HINT_CLOCK_SKEW_MS,
  PAIRING_HINT_LIFETIME_MS,
  PAIRING_HINT_MAX_BYTES,
  PAIRING_HINT_NAME_MAX_CHARS,
  PAIRING_HINT_VERSION,
} from "./index";

const now = vectors.now_ms;

describe("decodePairingHint", () => {
  test("uses the limits the producer is tested against", () => {
    expect(PAIRING_HINT_VERSION).toBe(vectors.version);
    expect(PAIRING_HINT_MAX_BYTES).toBe(vectors.max_bytes);
    expect(PAIRING_HINT_LIFETIME_MS).toBe(vectors.lifetime_ms);
    expect(PAIRING_HINT_CLOCK_SKEW_MS).toBe(vectors.clock_skew_ms);
    expect(PAIRING_HINT_NAME_MAX_CHARS).toBe(vectors.name_max_chars);
  });

  test("accepts every payload the producer writes, as exactly what it says", () => {
    for (const { description, payload } of [...vectors.valid, ...vectors.accepted]) {
      expect({ description, decoded: decodePairingHint(payload, now) }).toEqual({ description, decoded: { ok: true, hint: JSON.parse(payload) } });
    }
  });

  test("refuses each invalid payload with its reason", () => {
    for (const { description, payload, problem } of vectors.invalid) {
      expect({ description, decoded: decodePairingHint(payload, now) }).toEqual({ description, decoded: { ok: false, problem: problem as never } });
    }
  });

  test("a valid hint expires at its expiry, not before", () => {
    const payload = vectors.valid[0]!.payload;
    const { expires_ms } = JSON.parse(payload) as { expires_ms: number };
    expect(decodePairingHint(payload, expires_ms - 1).ok).toBe(true);
    expect(decodePairingHint(payload, expires_ms)).toEqual({ ok: false, problem: "expired" });
  });

  test("measures the bound in UTF-8 bytes, not characters", () => {
    // 200 characters, 600 bytes: within the bound by length, over it in bytes.
    const payload = JSON.stringify({ noli_pairing_hint: 1, name: "€".repeat(200) });
    expect(payload.length).toBeLessThan(PAIRING_HINT_MAX_BYTES);
    expect(decodePairingHint(payload, now)).toEqual({ ok: false, problem: "oversized" });
  });
});

describe("the published PairingHint schema", () => {
  const schema = JSON.parse(readFileSync(new URL("../../../protocol/noli-client.schema.json", import.meta.url), "utf8")) as {
    $defs: Record<string, { properties: Record<string, Record<string, unknown>>; required: string[]; additionalProperties?: boolean }>;
  };
  const hint = schema.$defs.PairingHint!;

  test("describes exactly the fields the decoder requires", () => {
    expect([...hint.required].sort()).toEqual(["expires_ms", "instance_id", "name", "noli_pairing_hint"]);
    expect(Object.keys(hint.properties).sort()).toEqual([...hint.required].sort());
    expect(hint.additionalProperties).toBe(false);
  });

  test("states the decoder's version, fingerprint and name bounds", () => {
    expect(hint.properties.noli_pairing_hint!.const).toBe(PAIRING_HINT_VERSION);
    expect(hint.properties.instance_id!.pattern).toBe("^[0-9a-f]{64}$");
    expect(hint.properties.name!.minLength).toBe(1);
    expect(hint.properties.name!.maxLength).toBe(PAIRING_HINT_NAME_MAX_CHARS);
  });
});
