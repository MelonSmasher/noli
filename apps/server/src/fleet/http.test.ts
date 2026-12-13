import {
  AuthAccessWriteScope,
  FLEET_GATED_CAPABILITIES,
  FLEET_REPLICA_MAX_BODY_BYTES,
  type FleetReplicaRequest,
  WS_METHODS,
} from "@noli/contracts";
import { describe, expect, it } from "@effect/vitest";
import * as Effect from "effect/Effect";
import * as Layer from "effect/Layer";
import * as Stream from "effect/Stream";
import * as HttpRouter from "effect/http/HttpRouter";

import * as MeshHttp from "../mesh/http.ts";
import * as MeshControl from "../mesh/MeshControl.ts";
import * as MeshControlTestkit from "../mesh/MeshControl.testkit.ts";
import * as MeshIngressTestkit from "../mesh/MeshIngress.testkit.ts";
import * as MeshSessions from "../mesh/MeshSessions.ts";
import { requiredScopeForRpcMethod } from "../auth/RpcAuthorization.ts";
import * as FleetHttp from "./http.ts";
import * as FleetSync from "./FleetSync.ts";

const FLEET_SYNC = "a".repeat(64);
const CONTROL_ONLY = "b".repeat(64);
// Stands in for the helper's preface: only the ingress socket can name a peer in the server.
const PEER_HEADER = "x-test-mesh-controller";

const controller = (controllerId: string, role: string) => ({
  controller_id: controllerId,
  name: controllerId.slice(0, 1),
  created_ms: 0,
  generation: "c".repeat(64),
  request_id: "d".repeat(64),
  role,
});

const helperStatus: MeshControl.HelperStatus = {
  enabled: true,
  state: "online",
  auth_url: null,
  error: null,
  instance_id: "server",
  name: "server",
  peers: [],
  servers: [],
  controllers: [controller(FLEET_SYNC, "control_fleet_sync"), controller(CONTROL_ONLY, "control")],
  pairings: [],
};

const served: Array<{ readonly transport: string; readonly frame: FleetReplicaRequest }> = [];

const unreached = (name: string) => () => Effect.die(`${name} is not reached by these tests`);

const layerServices = Layer.mergeAll(
  MeshIngressTestkit.layerHeader(PEER_HEADER),
  MeshControlTestkit.layer(Effect.succeed(helperStatus)),
  Layer.succeed(
    FleetSync.FleetSync,
    FleetSync.FleetSync.of({
      serve: (transport, frame) =>
        Effect.sync(() => {
          served.push({ transport, frame });
          return { policy_capabilities: 1 as const, gated: FLEET_GATED_CAPABILITIES };
        }),
      status: unreached("status")(),
      statusChanges: Stream.never,
      view: Stream.never,
      approveKey: unreached("approveKey"),
      setGrant: unreached("setGrant"),
      resolveConflict: unreached("resolveConflict"),
      setScope: unreached("setScope"),
      syncNow: unreached("syncNow")(),
    }),
  ),
);

const withHandler = <A>(use: (handler: (request: Request) => Promise<Response>) => Promise<A>) =>
  Effect.acquireUseRelease(
    Effect.sync(() =>
      HttpRouter.toWebHandler(
        FleetHttp.layerReplicaRoute.pipe(
          Layer.provide(MeshHttp.layerIngressGate),
          Layer.provideMerge(layerServices),
        ),
        { disableLogger: true },
      ),
    ),
    ({ handler }) => Effect.promise(() => use((request) => handler(request))),
    ({ dispose }) => Effect.promise(dispose),
  );

const replicaRequest = (controllerId: string | undefined, body: string) =>
  new Request("http://mesh.invalid/api/mesh/replica", {
    method: "POST",
    headers: {
      "content-type": "application/json",
      ...(controllerId === undefined ? {} : { [PEER_HEADER]: controllerId }),
    },
    body,
  });

const PROBE = JSON.stringify({ policy_capabilities: 1 });

describe("/api/mesh/replica", () => {
  it.live("answers only a controller holding control_fleet_sync, through the ingress", () =>
    withHandler(async (handler) => {
      served.length = 0;
      expect((await handler(replicaRequest(undefined, PROBE))).status).toBe(404);
      expect((await handler(replicaRequest(CONTROL_ONLY, PROBE))).status).toBe(404);
      expect((await handler(replicaRequest("e".repeat(64), PROBE))).status).toBe(404);
      expect(served).toEqual([]);

      const answer = await handler(replicaRequest(FLEET_SYNC, PROBE));
      expect(answer.status).toBe(200);
      expect(await answer.json()).toEqual({
        policy_capabilities: 1,
        gated: [...FLEET_GATED_CAPABILITIES],
      });
      // A controller tells an updated server its own capabilities with a second probe.
      const told = JSON.stringify({ policy_capabilities: 1, gated: ["targets"] });
      expect((await handler(replicaRequest(FLEET_SYNC, told))).status).toBe(200);
      expect(served).toEqual([
        { transport: `controller.${FLEET_SYNC}`, frame: { policy_capabilities: 1 } },
        {
          transport: `controller.${FLEET_SYNC}`,
          frame: { policy_capabilities: 1, gated: ["targets"] },
        },
      ]);
    }),
  );

  it.live("bounds the body before decoding it, and decodes strictly", () =>
    withHandler(async (handler) => {
      served.length = 0;
      const oversized = JSON.stringify({
        watch: { revision: 0 },
        pad: "x".repeat(FLEET_REPLICA_MAX_BODY_BYTES),
      });
      expect((await handler(replicaRequest(FLEET_SYNC, oversized))).status).toBe(413);
      const extra = JSON.stringify({ policy_capabilities: 1, extra: true });
      expect((await handler(replicaRequest(FLEET_SYNC, extra))).status).toBe(400);
      expect((await handler(replicaRequest(FLEET_SYNC, "{"))).status).toBe(400);
      const envelope = JSON.stringify({
        envelope: {
          protocol: 1,
          group: "fleet.paired.v1",
          sender: "a",
          frontier: { "fleet.policy": {} },
          authors: { "fleet.policy": ["a"] },
          operations: [],
          more: false,
          unknown: 1,
        },
      });
      expect((await handler(replicaRequest(FLEET_SYNC, envelope))).status).toBe(400);
      expect(served).toEqual([]);
    }),
  );
});

describe("fleet RPC scopes", () => {
  it("lets only a local administrator change grants, keys and conflicts", () => {
    const meshScopes = MeshSessions.meshControllerScopes("control_fleet_sync");
    for (const method of [
      WS_METHODS.fleetSetGrant,
      WS_METHODS.fleetApproveKey,
      WS_METHODS.fleetResolveConflict,
    ]) {
      const required = requiredScopeForRpcMethod(method);
      expect(required).toBe(AuthAccessWriteScope);
      expect(meshScopes).not.toContain(required);
    }
    expect(meshScopes).toContain(requiredScopeForRpcMethod(WS_METHODS.subscribeFleet));
  });
});
