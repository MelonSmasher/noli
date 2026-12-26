import { describe, expect, it } from "@effect/vitest";

import {
  decodeMeshPairingHint,
  encodeMeshPairingHint,
  MESH_PAIRING_HINT_CLOCK_SKEW_MS,
  MESH_PAIRING_HINT_LIFETIME_MS,
} from "./mesh.ts";

const ID = "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef";
const NOW = 1_800_000_000_000;
const hint = (fields: Record<string, unknown>) =>
  JSON.stringify({ noli_pairing_hint: 2, instance_id: ID, expires_ms: NOW + 60_000, ...fields });

describe("the QR pairing hint", () => {
  it("is three fields in a fixed order, and reads back as the machine it names", () => {
    const payload = encodeMeshPairingHint(ID, NOW);
    expect(payload).toEqual({
      text: `{"noli_pairing_hint":2,"instance_id":"${ID}","expires_ms":${NOW + MESH_PAIRING_HINT_LIFETIME_MS}}`,
      expiresMs: NOW + MESH_PAIRING_HINT_LIFETIME_MS,
    });
    expect(decodeMeshPairingHint(payload!.text, NOW)).toEqual({
      ok: true,
      hint: { instanceId: ID, expiresMs: NOW + MESH_PAIRING_HINT_LIFETIME_MS },
    });
  });

  it("is never made for an id Mesh Core does not report", () => {
    expect(encodeMeshPairingHint("", NOW)).toBeNull();
    expect(encodeMeshPairingHint(ID.toUpperCase(), NOW)).toBeNull();
  });

  it("refuses another kind of code, Noli 0.1's, a newer Noli's, and a broken one, each by name", () => {
    const problem = (text: string) => {
      const decoded = decodeMeshPairingHint(text, NOW);
      return decoded.ok ? null : decoded.problem;
    };
    expect(problem("https://example.com/pair")).toBe("not_noli");
    expect(problem(JSON.stringify({ instance_id: ID }))).toBe("not_noli");
    expect(problem(JSON.stringify([ID]))).toBe("not_noli");
    expect(problem(hint({ noli_pairing_hint: 1, name: "studio" }))).toBe("outdated");
    expect(problem(hint({ noli_pairing_hint: 3 }))).toBe("unknown_version");
    expect(problem(hint({ noli_pairing_hint: "2" }))).toBe("malformed");
    expect(problem(hint({ noli_pairing_hint: 0 }))).toBe("malformed");
    expect(
      problem(
        `{"noli_pairing_hint":2,"instance_id":"${ID}","expires_ms":${NOW + 60_000},"__proto__":{}}`,
      ),
    ).toBe("malformed");
    expect(problem(hint({ name: "studio" }))).toBe("malformed");
    expect(problem(hint({ address: "100.64.0.1:443" }))).toBe("malformed");
    expect(problem(hint({ instance_id: ID.toUpperCase() }))).toBe("malformed");
    expect(problem(hint({ expires_ms: NOW + 0.5 }))).toBe("malformed");
    expect(problem(" ".repeat(600))).toBe("oversized");
    // A repeated key could carry anything in its first copy; JSON.parse would keep only the last.
    expect(
      problem(
        `{"noli_pairing_hint":2,"instance_id":"anything","instance_id":"${ID}","expires_ms":${NOW + 60_000}}`,
      ),
    ).toBe("malformed");
    expect(problem(` ${hint({})}`)).toBe("malformed");
  });

  it("refuses an expired code, and one valid for longer than any code lives", () => {
    expect(decodeMeshPairingHint(hint({ expires_ms: NOW }), NOW)).toEqual({
      ok: false,
      problem: "expired",
    });
    const latest = NOW + MESH_PAIRING_HINT_LIFETIME_MS + MESH_PAIRING_HINT_CLOCK_SKEW_MS;
    expect(decodeMeshPairingHint(hint({ expires_ms: latest }), NOW).ok).toBe(true);
    expect(decodeMeshPairingHint(hint({ expires_ms: latest + 1 }), NOW)).toEqual({
      ok: false,
      problem: "future",
    });
    expect(decodeMeshPairingHint(hint({}), Number.NaN)).toEqual({ ok: false, problem: "expired" });
  });
});
