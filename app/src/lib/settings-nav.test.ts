import { expect, test } from "bun:test";
import { APP_SECTIONS, SETTINGS_NAV_GROUPS, SETTINGS_SECTIONS, forgeSignInCount, scopeSentence } from "./settings-sections";

test("the grouped nav lists every section exactly once, preferences first and data last", () => {
  expect(SETTINGS_NAV_GROUPS.map(group => group.label)).toEqual(["Preferences", "Agents", "Work", "Fleet", "Data"]);
  const ids = SETTINGS_SECTIONS.map(section => section.id);
  expect(new Set(ids).size).toBe(ids.length);
  expect([...ids].sort() as string[]).toEqual(Object.keys(APP_SECTIONS).sort());
  expect(SETTINGS_NAV_GROUPS[0]!.sections.map(section => section.id)).toEqual(["general", "appearance", "dictation"]);
  expect(SETTINGS_NAV_GROUPS.at(-1)!.sections.map(section => section.id)).toEqual(["storage", "archived", "diagnostics"]);
});

test("shared scope headers do not duplicate local or inline scope controls", () => {
  for (const { id } of SETTINGS_SECTIONS) {
    const usesHeaderScope = !APP_SECTIONS[id] && id !== "providers";
    expect(scopeSentence(id, false) !== null).toBe(usesHeaderScope);
    expect(scopeSentence(id, true) !== null).toBe(usesHeaderScope);
  }
  for (const id of ["dictation", "machines", "mesh"] as const) expect(scopeSentence(id, false)).toBeNull();
  expect(scopeSentence("general", true)?.mode).toBe("bulk");
  expect(scopeSentence("models", true)?.mode).toBe("defaults");
  expect(scopeSentence("provider_accounts", true)?.mode).toBe("read");
  expect(scopeSentence("archived", true)?.mode).toBe("read");
  expect(scopeSentence("diagnostics", false)?.machineOnly).toBe(true);
  expect(scopeSentence("skills", true)?.machineOnly).toBe(true);
});

test("diagnostics from this device's client name no machine, whatever machine is selected", () => {
  for (const fleet of [false, true]) {
    expect(scopeSentence("diagnostics", fleet, "client")).toEqual({ lead: "From this device", picker: false, mode: "read", machineOnly: true });
    expect(scopeSentence("diagnostics", fleet, "server")?.picker).toBe(true);
  }
  // The source only affects Diagnostics.
  expect(scopeSentence("general", false, "client")?.picker).toBe(true);
});

test("forge attention counts only accounts needing sign-in and deduplicates shared accounts across machines", () => {
  const first = { origin: { id: "https://git.example.com" }, accounts: [{ id: "shared", state: "needs_sign_in" }, { id: "ready", state: "ready" }, { id: "revoked", state: "revoked" }] };
  expect(forgeSignInCount([first, first])).toBe(1);
  expect(forgeSignInCount([first, { origin: { id: "https://other.example.com" }, accounts: [{ id: "shared", state: "needs_sign_in" }] }])).toBe(2);
  expect(forgeSignInCount([])).toBe(0);
});
