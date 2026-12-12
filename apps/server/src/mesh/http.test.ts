import * as NodeServices from "@effect/platform-node/NodeServices";
import { describe, expect, it } from "@effect/vitest";
import * as Effect from "effect/Effect";
import * as Layer from "effect/Layer";
import * as Option from "effect/Option";
import * as FetchHttpClient from "effect/http/FetchHttpClient";
import * as HttpRouter from "effect/http/HttpRouter";

import * as ServerConfig from "../config.ts";
import * as ProcessRunner from "../processRunner.ts";
import * as UserService from "../service/UserService.ts";
import * as HeadlessUpdate from "../update/HeadlessUpdate.ts";
import * as MeshHttp from "./http.ts";
import * as MeshControl from "./MeshControl.ts";
import * as MeshIngress from "./MeshIngress.ts";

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
  controllers: [{ controller_id: GRANTED, name: "Laptop", created_ms: 0 }],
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

const layerServices = Layer.mergeAll(
  Layer.mock(MeshIngress.MeshIngress)({
    peerOf: (request) =>
      Option.map(Option.fromNullishOr(request.headers[PEER_HEADER]), (controllerId) => ({
        controllerId,
      })),
    attach: () => {},
  }),
  Layer.mock(MeshControl.MeshControl)({ status: Effect.succeed(helperStatus) }),
  HeadlessUpdate.layer().pipe(
    Layer.provide(Layer.mock(UserService.UserService)({})),
    Layer.provide(Layer.mock(ProcessRunner.ProcessRunner)({})),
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
      HttpRouter.toWebHandler(MeshHttp.layerUpdateRoutes.pipe(Layer.provideMerge(layerServices)), {
        disableLogger: true,
      }),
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
