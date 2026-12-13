import type { FleetPeerStatus, FleetView } from "@noli/contracts";
import { describe, expect, it } from "vite-plus/test";

import { fleetPeerSharing } from "./MeshSharing.logic";

const transport = "server.peer";
const peer: FleetPeerStatus = {
  transport,
  direction: "server",
  name: "Peer",
  author: "author-1",
  problem: null,
  lastExchangeMs: null,
};
const view = (overrides: Partial<FleetView> = {}, peerOverrides: Partial<FleetPeerStatus> = {}) =>
  ({
    status: { group: "group-1", recovering: false, peers: [{ ...peer, ...peerOverrides }] },
    grants: [],
    conflicts: [],
    machineSettings: [],
    ...overrides,
  }) satisfies FleetView;

describe("fleetPeerSharing", () => {
  it("offers settings by default, and accounts, sign-ins and usage only by explicit grant", () => {
    expect(fleetPeerSharing(view(), transport, true)).toEqual({
      domains: [
        { domain: "fleet.policy", granted: true },
        { domain: "fleet.accounts", granted: false },
        { domain: "fleet.secrets", granted: false },
        { domain: "fleet.usage", granted: false },
      ],
      blocked: null,
    });
    const flipped = view({
      grants: [
        { transport, domain: "fleet.policy", granted: false },
        { transport, domain: "fleet.accounts", granted: true },
        { transport, domain: "fleet.secrets", granted: true },
        { transport, domain: "fleet.usage", granted: true },
        { transport: "server.other", domain: "fleet.policy", granted: true },
      ],
    });
    expect(fleetPeerSharing(flipped, transport, true)?.domains).toEqual([
      { domain: "fleet.policy", granted: false },
      { domain: "fleet.accounts", granted: true },
      { domain: "fleet.secrets", granted: true },
      { domain: "fleet.usage", granted: true },
    ]);
  });

  it("blocks changes outside the fleet or without access, and hides peers without fleet sync", () => {
    expect(fleetPeerSharing(view(), "server.unknown", true)).toBeNull();
    expect(fleetPeerSharing(view({}, { problem: "key_changed" }), transport, true)?.blocked).toBe(
      "not_in_fleet",
    );
    expect(fleetPeerSharing(view({}, { author: null }), transport, true)?.blocked).toBe(
      "not_in_fleet",
    );
    expect(
      fleetPeerSharing(
        view({ status: { group: null, recovering: false, peers: [peer] } }),
        transport,
        true,
      )?.blocked,
    ).toBe("not_in_fleet");
    expect(fleetPeerSharing(view({}, { problem: "unreachable" }), transport, false)?.blocked).toBe(
      "no_access",
    );
  });

  it("says a server that approved this machine without sharing refused it, not that it is pending", () => {
    expect(fleetPeerSharing(view({}, { problem: "not_allowed" }), transport, true)?.blocked).toBe(
      "not_allowed",
    );
    // On a controller this machine approved, the choice was made here: no pairing again to suggest.
    expect(
      fleetPeerSharing(
        view({}, { transport: "controller.peer", direction: "controller", problem: "not_allowed" }),
        "controller.peer",
        true,
      )?.blocked,
    ).toBe("not_in_fleet");
  });
});
