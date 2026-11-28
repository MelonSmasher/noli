import { expect, test } from "bun:test";
import type { MachineView } from "@melonsmasher/noli-contracts";
import { connectionText, startupText } from "./sources";

test("the startup screen says it is finishing the previous session while the old server stops", () => {
  expect(startupText("waiting_for_previous_server")).toBe("Finishing the previous session…");
  expect(startupText("upgrading_database")).toBe("Upgrading database… this can take a few minutes");
  for (const stage of ["starting_server", "handshake", "mesh", null] as const) {
    expect(startupText(stage)).toBe("Getting our bearings…");
  }
});

test("a machine waiting for its previous server reads as connecting, not failed", () => {
  const view = {
    machine: { id: "local", label: "This device", transport: { kind: "local" } },
    state: { state: "connecting", attempt: 1, stage: "waiting_for_previous_server" },
  } as MachineView;
  expect(connectionText(view)).toBe("Connecting… (finishing the previous session)");
});
