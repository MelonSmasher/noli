import { describe, expect, test } from "bun:test";
import type { FleetReplicaView } from "@melonsmasher/noli-contracts";
import { ReplicaDecisions, replicaLabel } from "./mesh-replicas";

const view = (basis: FleetReplicaView["basis"]): FleetReplicaView => ({ peer: "laptop", machine_label: "Laptop", basis, controller: true });

describe("ReplicaDecisions", () => {
  test("recovers from an initial fetch failure on the next refresh", async () => {
    let fail = true;
    const decisions = new ReplicaDecisions(async () => {
      if (fail) throw new Error("server starting");
      return [view("controller_only")];
    });
    expect(await decisions.refresh()).toBe(true);
    expect(decisions.views).toBeNull();
    expect(decisions.error).toContain("server starting");
    fail = false;
    expect(await decisions.refresh()).toBe(true);
    expect(decisions.error).toBeNull();
    expect(decisions.views?.[0]?.basis).toBe("controller_only");
  });

  test("shows a decision changed elsewhere (CLI) without any Mesh status change", async () => {
    let current = [view("controller_only")];
    const decisions = new ReplicaDecisions(async () => current);
    await decisions.refresh();
    expect(await decisions.refresh()).toBe(false);
    current = [view("host_approved")];
    expect(await decisions.refresh()).toBe(true);
    expect(replicaLabel(decisions.views?.[0], decisions.error)).toBe("Fleet sync on: allowed here");
  });

  test("keeps the last known decisions while a later refresh fails", async () => {
    let fail = false;
    const decisions = new ReplicaDecisions(async () => {
      if (fail) throw new Error("offline");
      return [view("host_approved")];
    });
    await decisions.refresh();
    fail = true;
    expect(await decisions.refresh()).toBe(true);
    expect(await decisions.refresh()).toBe(false);
    expect(decisions.views?.[0]?.basis).toBe("host_approved");
  });
});

test("control only never claims the device lacks access to the host", () => {
  expect(replicaLabel(view("controller_only"), null)).toBe("Control only: no automatic fleet sync");
  expect(replicaLabel(undefined, "Fleet sync status unavailable: x")).toBe("Fleet sync unknown");
});

test("a refused peer is never labelled as syncing (noli#142)", () => {
  const server: FleetReplicaView = { peer: "rack", machine_label: "Rack server", basis: "outgoing_server", controller: false, refused: true };
  expect(replicaLabel(server, null)).toBe("Fleet sync off: Rack server has not allowed this device");
  expect(replicaLabel({ ...view("controller_only"), refused: true }, null)).toBe("Control only: wants fleet sync, not allowed here");
  expect(replicaLabel({ ...server, refused: false }, null)).toBe("Fleet sync on: this device also controls it");
});
