import { expect, test } from "bun:test";
import type { Pairing } from "@melonsmasher/noli-contracts";
import { meshStateLabel, meshStateSettling, pairingCanApprove, qrModulesPath, tailscaleLoginUrl } from "./mesh";

const pairing: Pairing = {
  request_id: "request", peer_id: "node", instance_id: "identity", name: "Other device",
  direction: "incoming", code: "7f3a-91c2-0b4e-d6a8", state: "pending", expires_ms: 2000, error: null,
};

test("only local-provider HTTPS Tailscale login URLs may open", () => {
  expect(tailscaleLoginUrl("https://login.tailscale.com/a/example")).toBe("https://login.tailscale.com/a/example");
  expect(tailscaleLoginUrl("https://tailscale.com/")).toBe("https://tailscale.com/");
  for (const value of ["http://login.tailscale.com/a/example", "https://tailscale.com.evil.test/", "https://eviltailscale.com/", "https://login.tailscale.com@evil.test/", "https://user@login.tailscale.com/", "https://login.tailscale.com:8443/", "javascript:alert(1)", "file:///tmp/login", "not a URL"]) {
    expect(tailscaleLoginUrl(value)).toBeNull();
  }
});

test("a current incoming request requires local approval; an outgoing one first needs remote approval", () => {
  expect(pairingCanApprove(pairing, 1000)).toBe(true);
  expect(pairingCanApprove({ ...pairing, direction: "outgoing" }, 1000)).toBe(false);
  expect(pairingCanApprove({ ...pairing, direction: "outgoing", state: "approved" }, 1000)).toBe(true);
  expect(pairingCanApprove({ ...pairing, state: "approved" }, 1000)).toBe(false);
});

test("expired, terminal, missing-code, and unknown-direction pairings cannot authorize", () => {
  expect(pairingCanApprove(pairing, 2000)).toBe(false);
  expect(pairingCanApprove(pairing, 3000)).toBe(false);
  expect(pairingCanApprove({ ...pairing, code: "" }, 1000)).toBe(false);
  // A malformed code never looks comparable (noli#328): the emoji could not be shown.
  for (const code of ["ABCD EFGH IJKL", "7F3A-91C2-0B4E-D6A8", "7f3a91c20b4ed6a8", "7f3a-91c2-0b4e-d6a"]) {
    expect(pairingCanApprove({ ...pairing, code }, 1000)).toBe(false);
  }
  expect(pairingCanApprove({ ...pairing, direction: "both", state: "approved" }, 1000)).toBe(false);
  for (const state of ["complete", "rejected", "expired", "error"]) {
    expect(pairingCanApprove({ ...pairing, state }, 1000)).toBe(false);
    expect(pairingCanApprove({ ...pairing, direction: "outgoing", state }, 1000)).toBe(false);
  }
});

test("a flow-log policy refusal is labelled and polled as terminal, never as settling", () => {
  expect(meshStateLabel("policy_requires_logs")).toBe("Tailnet requires flow logs");
  expect(meshStateSettling("policy_requires_logs")).toBe(false);
  for (const state of ["starting", "needs_login", "needs_approval"]) expect(meshStateSettling(state)).toBe(true);
  for (const state of ["disabled", "online", "error", "suspended"]) expect(meshStateSettling(state)).toBe(false);
});

test("unknown helper states, including prototype names, are shown as reported", () => {
  expect(meshStateLabel("online")).toBe("Connected");
  for (const state of ["suspended", "constructor", "toString", "__proto__"]) expect(meshStateLabel(state)).toBe(state);
});

test("the pairing QR path fills exactly the dark modules", () => {
  const rows = ["1111111", "1000001", "0000000", "1010101", "0110110", "0000001", "1000000"];
  const filled = rows.map(row => [...row].map(() => "0"));
  for (const [, x, y, width] of qrModulesPath(rows).matchAll(/M(\d+) (\d+)h(\d+)v1h-\3z/g)) {
    for (let dx = 0; dx < Number(width); dx++) filled[Number(y)]![Number(x) + dx] = "1";
  }
  expect(filled.map(row => row.join(""))).toEqual(rows);
  expect(qrModulesPath(rows).replace(/M\d+ \d+h(\d+)v1h-\1z/g, "")).toBe("");
  expect(qrModulesPath(["000", "000"])).toBe("");
});
