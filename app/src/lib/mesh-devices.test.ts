import { expect, test } from "bun:test";
import type { MeshStatus } from "@melonsmasher/noli-contracts";
import { canPair, lastSeenText, meshClients, meshServers } from "./mesh-devices";

const status = (): MeshStatus => ({
  enabled: true, state: "online", instance_id: "self", name: "Self", error: null, pairings: [],
  peers: [{ peer_id: "node-a", instance_id: "a", name: "A", online: true, paired: false }],
  servers: [{ instance_id: "gone", peer_id: "node-gone", name: "Gone" }],
  controllers: [{ controller_id: "a", name: "A", created_ms: 1, generation: "g" }, { controller_id: "phone", name: "Phone", created_ms: 2, generation: "g" }],
});

test("a paired server missing from discovery is listed once and can't be paired again", () => {
  const [a, gone] = meshServers(status(), 0);
  expect(a).toMatchObject({ instanceId: "a", online: true, paired: false, controlsThis: true });
  expect(canPair(a!)).toBe(true);
  expect(gone).toMatchObject({ instanceId: "gone", peerId: null, online: null, paired: true });
  expect(canPair(gone!)).toBe(false);
});

test("one application identity under several Tailscale nodes is one server, through its online node", () => {
  const stale = status();
  stale.peers = [
    { peer_id: "node-old", instance_id: "a", name: "A", online: false, paired: false },
    { peer_id: "node-a", instance_id: "a", name: "A", online: true, paired: false },
    { peer_id: "node-older", instance_id: "a", name: "A", online: false, paired: false },
  ];
  const servers = meshServers(stale, 0);
  expect(servers.map(server => server.instanceId)).toEqual(["a", "gone"]);
  expect(servers[0]).toMatchObject({ peerId: "node-a", online: true });
  // A pairing in flight through the old node still blocks a second one.
  stale.pairings = [{ request_id: "r", peer_id: "node-old", instance_id: "a", name: "A", direction: "outgoing", code: "", state: "pending", expires_ms: 10, error: null }];
  expect(canPair(meshServers(stale, 0)[0]!)).toBe(false);
});

test("the server's role wins; without it only observed ingress decides", () => {
  expect(meshClients(status(), null).map(client => client.role)).toEqual(["server_capable", "unknown"]);
  const views = [{ controller_id: "phone", role: "client_only" as const, kind: "mobile" as const, client: null, connected: false, last_seen_ms: 5 }];
  expect(meshClients(status(), views).map(client => client.role)).toEqual(["server_capable", "client_only"]);
});

test("last seen reads as presence, age or never", () => {
  const ago = (ms: number) => (ms === 0 ? "now" : "5m");
  expect(lastSeenText({ connected: true, lastSeenMs: null }, ago)).toBe("Connected now");
  expect(lastSeenText({ connected: false, lastSeenMs: null }, ago)).toBe("Not connected since pairing");
  expect(lastSeenText({ connected: false, lastSeenMs: 0 }, ago)).toBe("Last seen just now");
  expect(lastSeenText({ connected: false, lastSeenMs: 1 }, ago)).toBe("Last seen 5m ago");
});
