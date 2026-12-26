import * as NodeServices from "@effect/platform-node/NodeServices";
import {
  AuthAccessWriteScope,
  AuthSessionId,
  type DesktopAppUpdateStatus,
  MESH_PROTOCOL_RANGE,
  MeshError,
  FLEET_REPLICA_PATH,
} from "@noli/contracts";
import { describe, expect, it } from "@effect/vitest";
import * as Effect from "effect/Effect";
import * as Layer from "effect/Layer";
import * as Option from "effect/Option";
import * as FetchHttpClient from "effect/http/FetchHttpClient";
import * as HttpRouter from "effect/http/HttpRouter";
import * as HttpServerResponse from "effect/http/HttpServerResponse";

import * as EnvironmentAuth from "../auth/EnvironmentAuth.ts";
import * as ServerConfig from "../config.ts";
import * as ProcessRunner from "../processRunner.ts";
import * as UserService from "../service/UserService.ts";
import * as DesktopTelemetryReceiver from "../resourceTelemetry/DesktopTelemetryReceiver.ts";
import * as HeadlessUpdate from "../update/HeadlessUpdate.ts";
import * as MeshHttp from "./http.ts";
import * as MeshControl from "./MeshControl.ts";
import * as MeshControlTestkit from "./MeshControl.testkit.ts";
import * as MeshHelper from "./MeshHelper.ts";
import * as MeshIngressTestkit from "./MeshIngress.testkit.ts";
import * as MeshPresence from "./MeshPresence.ts";
import * as MeshPresenceTestkit from "./MeshPresence.testkit.ts";
import * as MeshSessions from "./MeshSessions.ts";
import * as MeshSsh from "./MeshSsh.ts";

const GRANTED = "a".repeat(64);
const STRANGER = "b".repeat(64);
const FLEET = "e".repeat(64);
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
    {
      controller_id: FLEET,
      name: "Studio",
      created_ms: 0,
      generation: "f".repeat(64),
      request_id: "9".repeat(64),
      role: "control_fleet_sync",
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

// What the session route told presence, and the kind each session was issued for.
const observed: Array<{ readonly controllerId: string } & MeshPresence.MeshClientInfo> = [];
const issuedKinds: Array<string | undefined> = [];
// What the running helper's `--version` said about the forwarded mark.
let helperHonoursForwardedMark = true;
// What the desktop app last said about its own update, and the releases it was asked to install.
let appUpdate = Option.none<DesktopAppUpdateStatus>();
const askedReleases: Array<string> = [];

const layerServices = Layer.mergeAll(
  MeshIngressTestkit.layerHeader(PEER_HEADER),
  MeshControlTestkit.layer(Effect.succeed(helperStatus)),
  Layer.succeed(
    MeshHelper.MeshHelper,
    MeshHelper.MeshHelper.of({
      honoursForwardedMark: Effect.sync(() => helperHonoursForwardedMark),
    }),
  ),
  Layer.succeed(
    MeshSessions.MeshSessions,
    MeshSessions.MeshSessions.of({
      tokenFor: (_peer, kind) =>
        Effect.sync(() => issuedKinds.push(kind)).pipe(Effect.as("session-token")),
      end: () => Effect.void,
    }),
  ),
  // The real record, with the session route's observations also written down here.
  Layer.effect(
    MeshPresence.MeshPresence,
    Effect.map(MeshPresence.MeshPresence, (presence) =>
      MeshPresence.MeshPresence.of({
        ...presence,
        observe: (controllerId, info) =>
          Effect.sync(() => observed.push({ controllerId, ...info })).pipe(
            Effect.andThen(presence.observe(controllerId, info)),
          ),
      }),
    ),
  ).pipe(Layer.provide(MeshPresenceTestkit.layerTemp)),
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
    Layer.provide(
      DesktopTelemetryReceiver.layerTest({
        appUpdate: Effect.sync(() => appUpdate),
        installAppUpdate: (release) => Effect.sync(() => void askedReleases.push(release)),
      }),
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

  it.live("asks the desktop app to install its update, once, and follows what it reports", () =>
    withHandler(async (handler) => {
      const said = (
        attempt: DesktopAppUpdateStatus["attempt"],
        canInstall = true,
      ): DesktopAppUpdateStatus => ({
        version: 1,
        type: "appUpdate",
        canInstall,
        offer: "9.9.9",
        attempt,
      });
      const read = async () => (await handler(updateRequest("GET", GRANTED))).json();
      const offer = { version: "9.9.9" };

      // A Flatpak names the release but cannot take it.
      appUpdate = Option.some(said(null, false));
      expect(await read()).toMatchObject({ canUpdate: false, reason: "desktop", offer });
      expect((await handler(updateRequest("POST", GRANTED))).status).toBe(409);
      expect((await handler(updateRequest("POST", STRANGER))).status).toBe(403);
      expect(askedReleases).toEqual([]);

      // An earlier failure may be tried again, and does not answer for the new attempt.
      appUpdate = Option.some(said({ phase: "failed", to: "9.9.9" }));
      expect(await read()).toMatchObject({ canUpdate: true, desktop: true, offer });
      expect((await handler(updateRequest("POST", GRANTED))).status).toBe(202);
      expect(await read()).toMatchObject({ attempt: { phase: "starting", to: "9.9.9" } });
      expect((await handler(updateRequest("POST", GRANTED))).status).toBe(202);
      expect(askedReleases).toEqual(["9.9.9"]);

      appUpdate = Option.some(said({ phase: "downloading", to: "9.9.9" }));
      expect(await read()).toMatchObject({ canUpdate: true, attempt: { phase: "downloading" } });
      appUpdate = Option.some(said({ phase: "interrupted", to: "9.9.9" }));
      expect(await read()).toMatchObject({ canUpdate: false, reason: "unresolved" });
      appUpdate = Option.none();
    }),
  );

  it.live("installs only the release that was clicked", () =>
    withHandler(async (handler) => {
      askedReleases.length = 0;
      appUpdate = Option.some({
        version: 1,
        type: "appUpdate",
        canInstall: true,
        offer: "9.9.9",
        attempt: null,
      });
      const click = (body: string) =>
        handler(
          new Request("http://mesh.invalid/api/mesh/update", {
            method: "POST",
            headers: { [PEER_HEADER]: GRANTED, "content-type": "application/json" },
            body,
          }),
        );
      // The row showed 9.9.8, and the target has moved on: it says so and starts nothing.
      const stale = await click(JSON.stringify({ release: "9.9.8" }));
      expect(stale.status).toBe(409);
      expect(await stale.json()).toMatchObject({ offer: { version: "9.9.9" } });
      expect((await click("not json")).status).toBe(400);
      expect(askedReleases).toEqual([]);
      expect((await click(JSON.stringify({ release: "9.9.9" }))).status).toBe(202);
      expect(askedReleases).toEqual(["9.9.9"]);
      appUpdate = Option.none();
    }),
  );
});

const sessionRequest = (
  protocol?: { readonly min: number; readonly max: number },
  clientKind?: string,
) =>
  new Request("http://mesh.invalid/api/mesh/session", {
    method: "POST",
    headers: { [PEER_HEADER]: GRANTED, "content-type": "application/json" },
    ...(protocol === undefined
      ? {}
      : { body: JSON.stringify({ protocol, clientVersion: "9.9.9", clientKind }) }),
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

  it.live("marks the grant safe to forward only while the helper honours the forwarded mark", () =>
    withHandler(async (handler) => {
      helperHonoursForwardedMark = true;
      const guarded = await handler(sessionRequest({ min: served, max: served }));
      expect(await guarded.json()).toMatchObject({ forwardedGuard: true });

      // An older or source-built helper, or none running.
      helperHonoursForwardedMark = false;
      const unguarded = await handler(sessionRequest({ min: served, max: served }));
      expect(unguarded.status).toBe(200);
      expect(await unguarded.json()).not.toHaveProperty("forwardedGuard");
      helperHonoursForwardedMark = true;
    }),
  );

  it.live("records what a controller says it is, and labels its session with it alone", () =>
    withHandler(async (handler) => {
      observed.length = 0;
      issuedKinds.length = 0;
      expect((await handler(sessionRequest({ min: served, max: served }, "mobile"))).status).toBe(
        200,
      );
      // An older controller's body names no kind; one with no body presents nothing.
      expect((await handler(sessionRequest({ min: served, max: served }))).status).toBe(200);
      expect((await handler(sessionRequest())).status).toBe(200);
      expect(observed).toEqual([
        { controllerId: GRANTED, kind: "mobile", app: "Noli 9.9.9" },
        { controllerId: GRANTED, kind: undefined, app: "Noli 9.9.9" },
      ]);
      expect(issuedKinds).toEqual(["mobile", undefined, undefined]);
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

const CONSENT_PENDING = "e".repeat(64);
describe("a connection through a controller's loopback forward port", () => {
  // Stand-ins for routes outside this file, so a 404 is the gate's and not a missing route.
  const layerStubs = Layer.mergeAll(
    HttpRouter.add("POST", FLEET_REPLICA_PATH, Effect.succeed(HttpServerResponse.empty())),
    HttpRouter.add("POST", "/oauth/mcp/decision", Effect.succeed(HttpServerResponse.empty())),
    HttpRouter.add("POST", "/oauth/mcp/token", Effect.succeed(HttpServerResponse.empty())),
    HttpRouter.add("POST", "/api/auth/clients", Effect.succeed(HttpServerResponse.empty())),
    HttpRouter.add("POST", "/api/hooks/*", Effect.succeed(HttpServerResponse.empty())),
  );
  const withGatedHandler = <A>(
    use: (handler: (request: Request) => Promise<Response>) => Promise<A>,
  ) =>
    Effect.acquireUseRelease(
      Effect.sync(() =>
        HttpRouter.toWebHandler(
          Layer.mergeAll(
            MeshHttp.layerUpdateRoutes,
            MeshHttp.layerSessionRoute,
            layerStubs,
            MeshHttp.layerIngressGate,
          ).pipe(Layer.provideMerge(layerServices)),
          { disableLogger: true },
        ),
      ),
      ({ handler }) => Effect.promise(() => use((request) => handler(request))),
      ({ dispose }) => Effect.promise(dispose),
    );
  const request = (path: string, forwarded: boolean, controllerId = GRANTED) =>
    new Request(`http://mesh.invalid${path}`, {
      method: "POST",
      headers: {
        [PEER_HEADER]: controllerId,
        ...(forwarded ? { [`${PEER_HEADER}-forwarded`]: "1" } : {}),
        "content-type": "application/json",
      },
      body: "{}",
    });

  it.live("gets nothing this server grants on the controller's identity alone", () =>
    withGatedHandler(async (handler) => {
      // What a direct dial from the same controller gets on each path, then the same forwarded.
      const answered = [
        ["/api/mesh/session", GRANTED, 200],
        // A desktop app's server answers an update request with why it will not update.
        ["/api/mesh/update", GRANTED, 409],
        [FLEET_REPLICA_PATH, FLEET, 204],
        ["/oauth/mcp/decision", GRANTED, 204],
        ["/oauth/mcp/token", GRANTED, 204],
      ] as const;
      for (const [path, controllerId, direct] of answered) {
        expect((await handler(request(path, false, controllerId))).status, path).toBe(direct);
        expect((await handler(request(path, true, controllerId))).status, path).toBe(404);
      }
    }),
  );

  // The router decodes a path, collapses its slashes and drops a trailing one before matching.
  const spellings = (path: string) => [
    path,
    `${path}/`,
    path.replace("/api/", "/api//"),
    path.replace("/api/", "//api/"),
    path.replace("/api/m", "/api/%6D").replace("/api/a", "/api/%61").replace("/api/h", "/api/%68"),
    path.replace("/api/", "/%61pi/"),
    `${path}?a=1`,
  ];

  it.live("refuses a path however it is spelled", () =>
    withGatedHandler(async (handler) => {
      for (const path of spellings(FLEET_REPLICA_PATH)) {
        expect((await handler(request(path, false, GRANTED))).status, path).toBe(404);
        expect((await handler(request(path, false, FLEET))).status, path).toBe(204);
        expect((await handler(request(path, true, FLEET))).status, path).toBe(404);
      }
      for (const path of [...spellings("/api/auth/clients"), ...spellings("/api/hooks/any")]) {
        expect((await handler(request(path, false, GRANTED))).status, path).toBe(404);
      }
      expect((await handler(request("/api/%E0%A4%A", false, GRANTED))).status).toBe(404);
    }),
  );
});

const SESSION_HEADER = "x-test-session";

/** A local browser session (write scope only with the header) and a stand-in alias manager. */
const layerOpenServices = Layer.mergeAll(
  MeshIngressTestkit.layerHeader(PEER_HEADER),
  Layer.mock(EnvironmentAuth.EnvironmentAuth, {
    authenticateHttpRequest: (request) =>
      Effect.succeed({
        sessionId: AuthSessionId.make("mesh-open-test"),
        subject: "mesh-open-test",
        method: "browser-session-cookie",
        scopes: request.headers[SESSION_HEADER] === undefined ? [] : [AuthAccessWriteScope],
      }),
  }),
  Layer.succeed(
    MeshSsh.MeshSsh,
    MeshSsh.MeshSsh.of({
      status: Effect.die("status is not reached by these tests"),
      refresh: Effect.die("refresh is not reached by these tests"),
      aliasFor: (instanceId) =>
        instanceId === CONSENT_PENDING
          ? Effect.fail(new MeshError({ reason: "ssh_config_consent", detail: "add the lines" }))
          : Effect.succeed("noli-build-box"),
      prune: Effect.void,
      rewrite: Effect.void,
    }),
  ),
  NodeServices.layer,
);

const openRequest = (
  route: "editor" | "terminal",
  body: object,
  headers: Record<string, string> = { [SESSION_HEADER]: "1" },
) =>
  new Request(`http://mesh.invalid/api/mesh/${route}`, {
    method: "POST",
    headers: { "content-type": "application/json", ...headers },
    body: JSON.stringify(body),
  });

describe("/api/mesh/editor and /api/mesh/terminal", () => {
  const withOpenHandler = <A>(
    use: (handler: (request: Request) => Promise<Response>) => Promise<A>,
  ) =>
    Effect.acquireUseRelease(
      Effect.sync(() =>
        HttpRouter.toWebHandler(
          MeshHttp.layerOpenRoutes.pipe(Layer.provideMerge(layerOpenServices)),
          { disableLogger: true },
        ),
      ),
      ({ handler }) => Effect.promise(() => use((request) => handler(request))),
      ({ dispose }) => Effect.promise(dispose),
    );

  it.live("open only for a person at this machine, never a controller over the Mesh", () =>
    withOpenHandler(async (handler) => {
      const body = { instanceId: GRANTED, path: "/srv/app" };
      expect((await handler(openRequest("terminal", body, {}))).status).toBe(401);
      expect(
        (
          await handler(
            openRequest("terminal", body, { [SESSION_HEADER]: "1", [PEER_HEADER]: GRANTED }),
          )
        ).status,
      ).toBe(401);
      // Forwarded or not, a controller is never a person at this machine.
      expect(
        (
          await handler(
            openRequest("terminal", body, {
              [SESSION_HEADER]: "1",
              [PEER_HEADER]: GRANTED,
              [`${PEER_HEADER}-forwarded`]: "1",
            }),
          )
        ).status,
      ).toBe(401);
      expect(
        (await handler(openRequest("terminal", { instanceId: GRANTED, path: "srv/app" }))).status,
      ).toBe(400);
      expect(
        (await handler(openRequest("terminal", { instanceId: GRANTED, path: "/srv/a\nb" }))).status,
      ).toBe(400);
      // A paired Windows machine's paths; none it has holds a quote.
      const onWindows = async (path: string) =>
        (await handler(openRequest("editor", { instanceId: CONSENT_PENDING, path, editor: "zed" })))
          .status;
      expect(await onWindows(String.raw`C:\src\R&D`)).toBe(409);
      expect(await onWindows(String.raw`C:\src" & calc & "`)).toBe(400);
      expect(await onWindows("C:src")).toBe(400);
    }),
  );

  it.live("tells the client to ask before the first change to ~/.ssh/config", () =>
    withOpenHandler(async (handler) => {
      for (const route of ["editor", "terminal"] as const) {
        const response = await handler(
          openRequest(route, { instanceId: CONSENT_PENDING, path: "/srv/app", editor: "vscode" }),
        );
        expect(response.status).toBe(409);
        expect(await response.json()).toEqual({
          reason: "ssh_config_consent",
          detail: "add the lines",
        });
      }
    }),
  );

  it.live("refuses an editor that cannot open a folder on another machine", () =>
    withOpenHandler(async (handler) => {
      const response = await handler(
        openRequest("editor", { instanceId: GRANTED, path: "/srv/app", editor: "idea" }),
      );
      expect(response.status).toBe(409);
      expect(await response.json()).toMatchObject({ reason: "rejected" });
    }),
  );
});
