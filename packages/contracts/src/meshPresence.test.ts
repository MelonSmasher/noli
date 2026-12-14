import { describe, expect, it } from "@effect/vitest";
import * as Exit from "effect/Exit";
import * as Schema from "effect/Schema";

import { MeshSessionRequest } from "./mesh.ts";
import { MeshPresence, meshControllerRole, meshServerReach } from "./meshPresence.ts";

const RequestJson = Schema.fromJsonString(MeshSessionRequest);
const decodeRequest = Schema.decodeUnknownExit(RequestJson);
const encodeRequest = Schema.encodeSync(RequestJson);
const PresenceJson = Schema.fromJsonString(MeshPresence);
const decodePresence = Schema.decodeUnknownSync(PresenceJson);
const encodePresence = Schema.encodeSync(PresenceJson);

describe("MeshSessionRequest", () => {
  it("still decodes an older controller's body, which names no kind", () => {
    const decoded = decodeRequest(
      JSON.stringify({ protocol: { min: 1, max: 1 }, clientVersion: "0.1.0" }),
    );
    expect(Exit.isSuccess(decoded) && decoded.value).toEqual({
      protocol: { min: 1, max: 1 },
      clientVersion: "0.1.0",
    });
  });

  it("round-trips a declared kind and refuses one it does not know", () => {
    const body = {
      protocol: { min: 1, max: 2 },
      clientVersion: "0.2.0",
      clientKind: "mobile",
    } as const;
    expect(JSON.parse(encodeRequest(body))).toEqual(body);
    expect(Exit.isFailure(decodeRequest(JSON.stringify({ ...body, clientKind: "watch" })))).toBe(
      true,
    );
  });
});

describe("MeshPresence", () => {
  it("round-trips a snapshot", () => {
    const snapshot: MeshPresence = {
      controllers: [
        {
          controllerId: "a".repeat(64),
          role: "client_only",
          kind: "mobile",
          app: "Noli 0.2.0",
          connected: false,
          lastSeenMs: 1,
        },
      ],
      servers: [{ instanceId: "b".repeat(64), reachable: "helper_offline", lastReachedMs: null }],
    };
    expect(decodePresence(encodePresence(snapshot))).toEqual(snapshot);
  });
});

describe("meshControllerRole", () => {
  const PHONE = "1".repeat(64);
  const DESKTOP = "2".repeat(64);
  const SERVER = "3".repeat(64);
  const status = { peers: [{ instanceId: DESKTOP }], servers: [{ instanceId: SERVER }] };

  it("lets ingress win, and makes only a phone with no ingress client-only", () => {
    expect(meshControllerRole(status, DESKTOP, "mobile")).toBe("server_capable");
    expect(meshControllerRole(status, SERVER, null)).toBe("server_capable");
    expect(meshControllerRole(status, PHONE, "mobile")).toBe("client_only");
    expect(meshControllerRole(status, PHONE, "desktop")).toBe("unknown");
    expect(meshControllerRole(status, PHONE, null)).toBe("unknown");
  });
});

describe("meshServerReach", () => {
  const peer = (online: boolean) => ({ instanceId: "box", online });
  const status = { available: true, state: "online", peers: [peer(true)] };

  it("never calls a server offline before a discovery pass found it", () => {
    expect(meshServerReach(status, "box")).toBe("online");
    expect(meshServerReach({ ...status, peers: [peer(false)] }, "box")).toBe("offline");
    expect(meshServerReach({ ...status, peers: [] }, "box")).toBe("unknown");
    expect(meshServerReach({ ...status, state: "needs_login" }, "box")).toBe("helper_offline");
    expect(meshServerReach({ ...status, available: false }, "box")).toBe("helper_offline");
  });
});
