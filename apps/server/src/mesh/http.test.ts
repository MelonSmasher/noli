import * as NodeServices from "@effect/platform-node/NodeServices";
import { MESH_PROTOCOL_RANGE } from "@noli/contracts";
import { describe, expect, it } from "@effect/vitest";
import * as Effect from "effect/Effect";
import * as Layer from "effect/Layer";
import * as FetchHttpClient from "effect/http/FetchHttpClient";
import * as HttpRouter from "effect/http/HttpRouter";

import * as ServerConfig from "../config.ts";
import * as ProcessRunner from "../processRunner.ts";
import * as UserService from "../service/UserService.ts";
import * as HeadlessUpdate from "../update/HeadlessUpdate.ts";
import * as MeshHttp from "./http.ts";
import * as MeshControl from "./MeshControl.ts";
import * as MeshControlTestkit from "./MeshControl.testkit.ts";
import * as MeshIngressTestkit from "./MeshIngress.testkit.ts";
import * as MeshSessions from "./MeshSessions.ts";

const GRANTED = "a".repeat(64);
const STRANGER = "b".repeat(64);
// Stands in for the helper's preface: only the ingress socket can name a peer in the server.
const PEER_HEADER = "x-test-mesh-controller";

const helperStatus: MeshControl.HelperStatus = {
  enabled: true,
  state: "online",
  auth_url: null,
  error: null,
  instance_id: "server",
  name: "server",
  peers: [],
  servers: [],
  controllers: [
    {
      controller_id: GRANTED,
      name: "Laptop",
      created_ms: 0,
      generation: "c".repeat(64),
      request_id: "d".repeat(64),
      role: "control",
    },
  ],
  pairings: [],
};

/** A server the desktop app bundles. */
const layerDesktopConfig = Layer.effect(
  ServerConfig.ServerConfig,
  Effect.gen(function* () {
    const config = yield* ServerConfig.ServerConfig;
    return { ...config, mode: "desktop" } satisfies ServerConfig.ServerConfig["Service"];
  }),
).pipe(Layer.provide(ServerConfig.layerTest(process.cwd(), { prefix: "noli-mesh-http-test-" })));

const unreached = (name: string) => Effect.die(`${name} is not reached by these tests`);

const layerServices = Layer.mergeAll(
  MeshIngressTestkit.layerHeader(PEER_HEADER),
  MeshControlTestkit.layer(Effect.succeed(helperStatus)),
  Layer.succeed(
    MeshSessions.MeshSessions,
    MeshSessions.MeshSessions.of({
      tokenFor: () => Effect.succeed("session-token"),
      end: () => Effect.void,
    }),
  ),
  HeadlessUpdate.layer().pipe(
    // A desktop server never installs or restarts a user service.
    Layer.provide(
      Layer.succeed(
        UserService.UserService,
        UserService.UserService.of({
          install: unreached("install"),
          uninstall: unreached("uninstall"),
          status: unreached("status"),
          restart: unreached("restart"),
        }),
      ),
    ),
    Layer.provide(ProcessRunner.layer),
    Layer.provide(FetchHttpClient.layer),
    Layer.provide(layerDesktopConfig),
    Layer.provide(NodeServices.layer),
  ),
);

const updateRequest = (method: "GET" | "POST", controllerId?: string) =>
  new Request("http://mesh.invalid/api/mesh/update", {
    method,
    headers: controllerId === undefined ? {} : { [PEER_HEADER]: controllerId },
  });

const withHandler = <A>(use: (handler: (request: Request) => Promise<Response>) => Promise<A>) =>
  Effect.acquireUseRelease(
    Effect.sync(() =>
      HttpRouter.toWebHandler(
        Layer.mergeAll(MeshHttp.layerUpdateRoutes, MeshHttp.layerSessionRoute).pipe(
          Layer.provideMerge(layerServices),
        ),
        { disableLogger: true },
      ),
    ),
    ({ handler }) => Effect.promise(() => use((request) => handler(request))),
    ({ dispose }) => Effect.promise(dispose),
  );

describe("/api/mesh/update", () => {
  it.live("answers only a paired controller that holds a grant here", () =>
    withHandler(async (handler) => {
      expect((await handler(updateRequest("GET"))).status).toBe(404);
      expect((await handler(updateRequest("GET", STRANGER))).status).toBe(403);
      expect((await handler(updateRequest("POST", STRANGER))).status).toBe(403);
    }),
  );

  it.live("tells a controller that a desktop app's server updates with the app", () =>
    withHandler(async (handler) => {
      const status = await handler(updateRequest("GET", GRANTED));
      expect(status.status).toBe(200);
      const body = await status.json();
      expect(body).toMatchObject({ v: 1, canUpdate: false, reason: "desktop" });
      expect(body).not.toHaveProperty("offer");

      const refused = await handler(updateRequest("POST", GRANTED));
      expect(refused.status).toBe(409);
      expect(await refused.json()).toEqual(body);
    }),
  );
});

const sessionRequest = (protocol?: { readonly min: number; readonly max: number }) =>
  new Request("http://mesh.invalid/api/mesh/session", {
    method: "POST",
    headers: { [PEER_HEADER]: GRANTED, "content-type": "application/json" },
    ...(protocol === undefined
      ? {}
      : { body: JSON.stringify({ protocol, clientVersion: "9.9.9" }) }),
  });

describe("/api/mesh/session", () => {
  const served = MESH_PROTOCOL_RANGE.max;

  it.live("opens a session for a controller that speaks this server's protocol", () =>
    withHandler(async (handler) => {
      const granted = await handler(sessionRequest({ min: served, max: served }));
      expect(granted.status).toBe(200);
      expect(await granted.json()).toMatchObject({
        bearerToken: "session-token",
        protocolVersions: [served],
      });
      // An older controller names no versions; the descriptor check is left to decide.
      expect((await handler(sessionRequest())).status).toBe(200);
    }),
  );

  it.live("refuses a newer controller with server_update_required, and no session", () =>
    withHandler(async (handler) => {
      const refused = await handler(sessionRequest({ min: served + 1, max: served + 2 }));
      expect(refused.status).toBe(409);
      const body = await refused.json();
      expect(body).toMatchObject({ code: "server_update_required", protocolVersions: [served] });
      expect(body).not.toHaveProperty("bearerToken");
    }),
  );

  it.live("refuses an older controller with client_update_required, and no session", () =>
    withHandler(async (handler) => {
      const refused = await handler(sessionRequest({ min: served - 2, max: served - 1 }));
      expect(refused.status).toBe(409);
      const body = await refused.json();
      expect(body).toMatchObject({ code: "client_update_required", protocolVersions: [served] });
      expect(body).not.toHaveProperty("bearerToken");
    }),
  );
});
