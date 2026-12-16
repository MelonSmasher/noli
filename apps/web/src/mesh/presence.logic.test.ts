import type { MeshStatus } from "@noli/contracts";
import { describe, expect, it } from "vite-plus/test";

import {
  meshControllerPresence,
  meshLastSeen,
  meshServerState,
  meshTransportOnline,
} from "./presence.logic";

const PHONE = "1".repeat(64);
const BOX = "2".repeat(64);

const status = (overrides: Partial<MeshStatus> = {}): MeshStatus => ({
  available: true,
  enabled: true,
  state: "online",
  authUrl: null,
  error: null,
  instanceId: "this-machine",
  name: "this-machine",
  peers: [{ peerId: "peer-box", instanceId: BOX, name: "box", online: true, paired: true }],
  servers: [{ instanceId: BOX, peerId: "peer-box", name: "box" }],
  controllers: [],
  pairings: [],
  ...overrides,
});

describe("meshControllerPresence", () => {
  it("takes the server's view, and without it never guesses a phone", () => {
    const phone = {
      controllerId: PHONE,
      role: "client_only",
      kind: "mobile",
      app: "Noli 1",
      connected: true,
      lastSeenMs: null,
    } as const;
    expect(meshControllerPresence(status(), { controllers: [phone], servers: [] }, PHONE)).toBe(
      phone,
    );
    expect(meshControllerPresence(status(), null, PHONE).role).toBe("unknown");
    // A controller that also serves was discovered: that is ingress, not a guess.
    expect(meshControllerPresence(status(), null, BOX).role).toBe("server_capable");
  });
});

describe("meshLastSeen", () => {
  it("is connected now, last seen at a time, or never since pairing", () => {
    expect(meshLastSeen({ connected: true, lastSeenMs: 5 })).toEqual({ _tag: "connected" });
    expect(meshLastSeen({ connected: false, lastSeenMs: 5 })).toEqual({ _tag: "seen", atMs: 5 });
    expect(meshLastSeen({ connected: false, lastSeenMs: null })).toEqual({ _tag: "never" });
  });
});

describe("meshTransportOnline", () => {
  it("asks discovery for a server and this machine's ingress for a controller", () => {
    expect(meshTransportOnline(status(), null, `server.${BOX}`)).toBe(true);
    expect(meshTransportOnline(status({ state: "disabled" }), null, `server.${BOX}`)).toBe(false);
    expect(meshTransportOnline(null, null, `server.${BOX}`)).toBe(false);
    const presence = (connected: boolean) => ({
      controllers: [
        {
          controllerId: PHONE,
          role: "unknown",
          kind: null,
          app: null,
          connected,
          lastSeenMs: null,
        } as const,
      ],
      servers: [],
    });
    expect(meshTransportOnline(status(), presence(true), `controller.${PHONE}`)).toBe(true);
    expect(meshTransportOnline(status(), presence(false), `controller.${PHONE}`)).toBe(false);
  });
});

describe("meshServerState", () => {
  it("gives offline one reason, and none before discovery found the server", () => {
    expect(meshServerState(status(), null, BOX, "connected")).toBe("online");
    expect(meshServerState(status({ state: "disabled" }), null, BOX, "offline")).toBe("mesh_off");
    expect(meshServerState(status({ available: false }), null, BOX, null)).toBe("mesh_off");
    const silent = status({
      peers: [{ peerId: "peer-box", instanceId: BOX, name: "box", online: false, paired: true }],
    });
    expect(meshServerState(silent, null, BOX, "unsupported")).toBe("not_answering");
    // It answered after that discovery pass: not "not answering" beside "last answered just now".
    const answered = {
      controllers: [],
      servers: [{ instanceId: BOX, reachable: "online", lastReachedMs: 1 } as const],
    };
    expect(meshServerState(silent, answered, BOX, null)).toBe("connecting");
    expect(meshServerState(status(), null, BOX, "unsupported")).toBe("needs_update");
    expect(meshServerState(status({ peers: [] }), null, BOX, "offline")).toBe("not_discovered");
    expect(meshServerState(status(), null, BOX, "reconnecting")).toBe("connecting");
    expect(meshServerState(status(), null, BOX, null)).toBe("connecting");
  });
});
