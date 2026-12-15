import { expect, it } from "@effect/vitest";
import * as Option from "effect/Option";

import {
  accessRole,
  approvalRole,
  requestedGrants,
  resolveShareMachine,
  shareCandidates,
} from "./mesh.ts";

it("approves chat only or fleet sync, never both", () => {
  expect(approvalRole({ chatOnly: false, fleetSync: false })).toBe("control");
  expect(approvalRole({ chatOnly: true, fleetSync: false })).toBe("control_no_ssh");
  expect(approvalRole({ chatOnly: false, fleetSync: true })).toBe("control_fleet_sync");
  expect(approvalRole({ chatOnly: true, fleetSync: true })).toEqual({
    conflict: "--chat-only and --fleet-sync cannot be combined: chat only never syncs.",
  });
});

it("changes access to exactly one role", () => {
  expect(accessRole({ full: true, fleetSync: false, chatOnly: false })).toBe("control");
  expect(accessRole({ full: false, fleetSync: true, chatOnly: false })).toBe("control_fleet_sync");
  expect(accessRole({ full: false, fleetSync: false, chatOnly: true })).toBe("control_no_ssh");
  for (const flags of [
    { full: false, fleetSync: false, chatOnly: false },
    { full: true, fleetSync: true, chatOnly: false },
    { full: false, fleetSync: true, chatOnly: true },
  ]) {
    expect(accessRole(flags)).toEqual({
      conflict: "Choose one of --full, --fleet-sync or --chat-only.",
    });
  }
});

it("shares only the categories a flag names", () => {
  expect(
    requestedGrants({
      settings: Option.none(),
      accounts: Option.some(true),
      signIns: Option.some(true),
      usage: Option.some(false),
    }),
  ).toEqual([
    { domain: "fleet.accounts", granted: true },
    { domain: "fleet.secrets", granted: true },
    { domain: "fleet.usage", granted: false },
  ]);
  const none = Option.none<boolean>();
  expect(requestedGrants({ settings: none, accounts: none, signIns: none, usage: none })).toEqual(
    [],
  );
});

it("finds a paired machine by name or the start of its id, and lists the others otherwise", () => {
  const candidates = shareCandidates({
    servers: [{ instance_id: "inst-b1", peer_id: "peer-b", name: "box" }],
    controllers: [
      {
        controller_id: "ctrl-c1",
        name: "laptop",
        created_ms: 0,
        generation: "1",
        request_id: "r1",
        role: "control_fleet_sync",
      },
      {
        controller_id: "ctrl-c2",
        name: "box",
        created_ms: 0,
        generation: "1",
        request_id: "r2",
        role: "control",
      },
    ],
  });
  expect(resolveShareMachine(candidates, "laptop")).toEqual({
    name: "laptop",
    id: "ctrl-c1",
    transport: "controller.ctrl-c1",
  });
  expect(resolveShareMachine(candidates, "inst")).toEqual({
    name: "box",
    id: "inst-b1",
    transport: "server.inst-b1",
  });
  expect(resolveShareMachine(candidates, "box")).toEqual({
    problem:
      "More than one paired machine matches box. Name one by more of its id:\n  box  inst-b1\n  box  ctrl-c2",
  });
  expect(resolveShareMachine(candidates, "ctrl")).toEqual({
    problem:
      "More than one paired machine matches ctrl. Name one by more of its id:\n  laptop  ctrl-c1\n  box  ctrl-c2",
  });
  expect(resolveShareMachine(candidates, "phone")).toEqual({
    problem:
      "No paired machine matches phone. Paired machines:\n  box  inst-b1\n  laptop  ctrl-c1\n  box  ctrl-c2",
  });
  expect(resolveShareMachine([], "box")).toEqual({
    problem: "No machine is paired with this one. Pair one with `mesh pair` first.",
  });
});

it("lists a machine paired both ways once, under the transport this machine dials", () => {
  const candidates = shareCandidates({
    servers: [{ instance_id: "inst-b1", peer_id: "peer-b", name: "box" }],
    controllers: [
      {
        controller_id: "inst-b1",
        name: "box",
        created_ms: 0,
        generation: "1",
        request_id: "r1",
        role: "control_fleet_sync",
      },
    ],
  });
  expect(candidates).toEqual([{ name: "box", id: "inst-b1", transport: "server.inst-b1" }]);
  expect(resolveShareMachine(candidates, "box")).toEqual(candidates[0]);
});
