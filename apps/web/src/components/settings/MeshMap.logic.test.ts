import type { FleetPeerStatus, FleetView, MeshStatus } from "@noli/contracts";
import { describe, expect, it } from "vite-plus/test";

import { buildMeshMap } from "./MeshMap.logic";

const status = {
  name: "desk",
  servers: [
    { instanceId: "both", peerId: "p1", name: "box" },
    { instanceId: "dialed", peerId: "p2", name: "cloud" },
  ],
  controllers: [
    {
      controllerId: "both",
      name: "box",
      createdMs: 0,
      generation: "1",
      requestId: "r1",
      role: "control_fleet_sync",
    },
    {
      controllerId: "laptop",
      name: "laptop",
      createdMs: 0,
      generation: "1",
      requestId: "r2",
      role: "control",
    },
  ],
} as unknown as MeshStatus;

const peer = (transport: string, offers?: FleetPeerStatus["offers"]): FleetPeerStatus => ({
  transport,
  direction: transport.startsWith("server.") ? "server" : "controller",
  name: transport,
  author: `author-${transport}`,
  problem: null,
  lastExchangeMs: offers === undefined ? null : 1,
  ...(offers === undefined ? {} : { offers }),
});

const view = {
  status: {
    group: "fleet",
    recovering: false,
    peers: [peer("server.both", ["fleet.policy"]), peer("server.dialed")],
    relayed: [
      { author: "author-far", name: "far", via: "server.both", domains: ["fleet.secrets"] },
    ],
  },
  grants: [
    { transport: "server.both", domain: "fleet.secrets", granted: true },
    { transport: "server.both", domain: "fleet.policy", granted: true },
    { transport: "server.dialed", domain: "fleet.secrets", granted: true },
  ],
} as unknown as FleetView;

const statesOf = (layer: Parameters<typeof buildMeshMap>[2]) =>
  Object.fromEntries(
    buildMeshMap(status, view, layer).edges.map((edge) => [edge.to, edge.state] as const),
  );

describe("mesh map", () => {
  it("draws each machine once, with who uses whom", () => {
    const map = buildMeshMap(status, view, "control");
    expect(map.nodes.map((node) => node.name).sort()).toEqual(["box", "cloud", "desk", "laptop"]);
    expect(statesOf("control")).toEqual({
      both: "uses_both",
      dialed: "uses_it",
      laptop: "uses_this",
    });
  });

  it("says only what this machine knows about each kind of sharing", () => {
    // Shared back at the last exchange; not yet exchanged; a controller that does not sync.
    expect(statesOf("fleet.policy")).toEqual({ both: "both", dialed: "off_here" });
    expect(statesOf("fleet.secrets")).toEqual({
      both: "waiting_there",
      dialed: "unknown",
      "relayed:author-far": "relayed",
    });
  });

  it("keeps every machine inside the drawing", () => {
    const map = buildMeshMap(status, view, "fleet.secrets");
    for (const node of map.nodes) {
      expect(node.x).toBeGreaterThan(0);
      expect(node.y).toBeGreaterThan(0);
      expect(node.x).toBeLessThan(map.width);
      expect(node.y).toBeLessThan(map.height);
    }
  });
});
