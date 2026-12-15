import type { FleetPeerStatus, FleetView } from "@noli/contracts";
import { describe, expect, it } from "vite-plus/test";

import {
  fleetDomainsWaiting,
  fleetPeerSharing,
  fleetShareCommand,
  fleetSharesEverything,
} from "./MeshSharing.logic";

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
        { domain: "fleet.policy", granted: true, offered: null },
        { domain: "fleet.accounts", granted: false, offered: null },
        { domain: "fleet.secrets", granted: false, offered: null },
        { domain: "fleet.usage", granted: false, offered: null },
      ],
      canChange: true,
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
      { domain: "fleet.policy", granted: false, offered: null },
      { domain: "fleet.accounts", granted: true, offered: null },
      { domain: "fleet.secrets", granted: true, offered: null },
      { domain: "fleet.usage", granted: true, offered: null },
    ]);
  });

  it("reports a domain on here that the peer does not share back as waiting", () => {
    const grants = [
      { transport, domain: "fleet.accounts", granted: true },
      { transport, domain: "fleet.usage", granted: true },
    ] as const;
    const onlySettings = fleetPeerSharing(
      view({ grants }, { offers: ["fleet.policy"] }),
      transport,
      true,
    );
    expect(fleetDomainsWaiting(onlySettings!.domains)).toEqual(["fleet.accounts", "fleet.usage"]);
    const both = fleetPeerSharing(
      view({ grants }, { offers: ["fleet.policy", "fleet.accounts", "fleet.usage"] }),
      transport,
      true,
    );
    expect(fleetDomainsWaiting(both!.domains)).toEqual([]);
    // An older server, or no exchange yet: nothing is known to wait.
    expect(
      fleetDomainsWaiting(fleetPeerSharing(view({ grants }), transport, true)!.domains),
    ).toEqual([]);
  });

  it("shows no switch that could not take effect", () => {
    expect(fleetPeerSharing(view(), "server.unknown", true)).toBeNull();
    // A server that approved this machine without sharing, a changed key, no fleet yet.
    expect(fleetPeerSharing(view({}, { problem: "not_allowed" }), transport, true)).toBeNull();
    expect(fleetPeerSharing(view({}, { problem: "key_changed" }), transport, true)).toBeNull();
    expect(fleetPeerSharing(view({}, { author: null }), transport, true)).toBeNull();
    expect(
      fleetPeerSharing(
        view({ status: { group: null, recovering: false, peers: [peer] } }),
        transport,
        true,
      ),
    ).toBeNull();
  });

  it("keeps the switches for a fleet member that is offline, read-only without access", () => {
    const offline = view({}, { problem: "unreachable" });
    expect(fleetPeerSharing(offline, transport, true)?.canChange).toBe(true);
    expect(fleetPeerSharing(offline, transport, false)?.canChange).toBe(false);
  });
});

describe("fixing sharing from the other machine", () => {
  it("names this machine and only the categories still waiting", () => {
    expect(fleetShareCommand("desk-pc", ["fleet.secrets", "fleet.usage"])).toBe(
      "noli mesh share desk-pc --sign-ins on --usage on",
    );
    expect(fleetShareCommand("Desk PC", ["fleet.accounts"])).toBe(
      'noli mesh share "Desk PC" --accounts on',
    );
  });

  it("says everything syncs only when every category is on here and shared back", () => {
    const on = (offered: boolean | null) =>
      (["fleet.policy", "fleet.accounts", "fleet.secrets", "fleet.usage"] as const).map(
        (domain) => ({ domain, granted: true, offered }),
      );
    expect(fleetSharesEverything(on(true))).toBe(true);
    expect(fleetSharesEverything(on(null))).toBe(false);
    expect(
      fleetSharesEverything([
        ...on(true).slice(1),
        { domain: "fleet.policy", granted: false, offered: true },
      ]),
    ).toBe(false);
  });
});
