import {
  AuthAccessReadScope,
  AuthAccessWriteScope,
  AuthEnvironmentMaintainScope,
  type AuthEnvironmentScope,
  MeshCommand,
  type MeshError,
  MeshOpenInEditorInput,
  MeshOpenTerminalInput,
  MeshOpenRouteInput,
  type MeshSessionGrant,
  type MeshSessionRefusal,
  MeshSessionRequest,
  MeshUpdateRequest,
  meshServedProtocolVersions,
  meshUpdateRunning,
  selectMeshProtocolVersion,
  FLEET_REPLICA_PATH,
} from "@noli/contracts";
import * as Effect from "effect/Effect";
import * as Layer from "effect/Layer";
import * as Option from "effect/Option";
import * as Schema from "effect/Schema";
import { HttpRouter, HttpServerRequest, HttpServerResponse } from "effect/http";

import packageJson from "../../package.json" with { type: "json" };

import * as EnvironmentAuth from "../auth/EnvironmentAuth.ts";
import * as ServerMachine from "../environment/ServerEnvironmentMachine.ts";
import * as HeadlessUpdate from "../update/HeadlessUpdate.ts";
import * as Mesh from "./Mesh.ts";
import * as MeshControl from "./MeshControl.ts";
import * as MeshEditorLaunch from "./MeshEditorLaunch.ts";
import * as MeshHelper from "./MeshHelper.ts";
import * as MeshIngress from "./MeshIngress.ts";
import * as MeshPresence from "./MeshPresence.ts";
import * as MeshSessions from "./MeshSessions.ts";
import * as MeshSsh from "./MeshSsh.ts";
import * as MeshTerminalLaunch from "./MeshTerminalLaunch.ts";

const NO_STORE = { "cache-control": "no-store" };
const notFound = HttpServerResponse.empty({ status: 404 });

/**
 * What a paired controller may ask of this server: the session bootstrap, the descriptor, the
 * sockets, the API behind its session, and the `/mcp` sign-in a linked environment makes with a
 * pairing code from here. Sign-in pages, session management, webhooks and the web app belong to
 * people at this machine.
 */
const controllerMayRequest = (path: string) =>
  path === "/ws" ||
  path.startsWith("/ws/") ||
  path === "/.well-known/noli/environment" ||
  Object.hasOwn(LINK_SIGN_IN_PATHS, path) ||
  (path.startsWith("/api/") &&
    !path.startsWith("/api/hooks/") &&
    (!path.startsWith("/api/auth/") ||
      path === "/api/auth/session" ||
      path.startsWith("/api/auth/websocket-ticket")));

const LINK_SIGN_IN_PATHS: Record<string, true> = {
  "/mcp": true,
  "/oauth/mcp/register": true,
  "/oauth/mcp/decision": true,
  "/oauth/mcp/token": true,
  "/oauth/mcp/revoke": true,
};

/**
 * What this server grants on a controller's Mesh identity alone: a session, an update, fleet
 * replication, and a peer link's approval and token. A forwarded connection never reaches them,
 * since anything that can open the controller's loopback port carries that identity.
 */
const IDENTITY_ONLY_PATHS: ReadonlySet<string> = new Set([
  Mesh.MESH_SESSION_PATH,
  Mesh.MESH_UPDATE_PATH,
  FLEET_REPLICA_PATH,
  "/oauth/mcp/decision",
  "/oauth/mcp/token",
]);

/**
 * The path as the router will match it: decoded, slashes collapsed, no trailing one. Comparing the
 * path as sent would let another spelling of a refused path through. Null when it cannot be decoded.
 */
const routedPath = (url: string): string | null => {
  try {
    const path = decodeURIComponent(url.split(/[?#;]/, 1)[0] ?? "").replace(/\/{2,}/g, "/");
    return path.length > 1 && path.endsWith("/") ? path.slice(0, -1) : path;
  } catch {
    return null;
  }
};

export const layerIngressGate = HttpRouter.middleware(
  (httpEffect) =>
    Effect.flatMap(MeshIngress.MeshIngress, (ingress) =>
      Effect.flatMap(HttpServerRequest.HttpServerRequest, (request) => {
        const peer = ingress.peerOf(request);
        if (Option.isNone(peer)) return httpEffect;
        const path = routedPath(request.url);
        if (path === null) return Effect.succeed(notFound);
        if (peer.value.forwarded === true && IDENTITY_ONLY_PATHS.has(path)) {
          return Effect.succeed(notFound);
        }
        if (path === FLEET_REPLICA_PATH) {
          return Effect.flatMap(MeshControl.fleetSyncGranted(peer.value.controllerId), (granted) =>
            granted ? httpEffect : Effect.succeed(notFound),
          );
        }
        return controllerMayRequest(path) ? httpEffect : Effect.succeed(notFound);
      }),
    ),
  { global: true },
);

const decodeUpdateRequest = Schema.decodeUnknownOption(Schema.fromJsonString(MeshUpdateRequest));
const decodeSessionRequest = Schema.decodeUnknownEffect(MeshSessionRequest);

/**
 * The paired controller's side of "no second code": its helper-authenticated stream asks for the
 * session this server keeps for it. Nothing reaches this handler except through the ingress.
 * A controller that shares no protocol version with this server gets no session, only which side
 * must update; an older controller names no versions and is left to the descriptor check.
 */
export const layerSessionRoute = HttpRouter.add(
  "POST",
  Mesh.MESH_SESSION_PATH,
  Effect.gen(function* () {
    const ingress = yield* MeshIngress.MeshIngress;
    const sessions = yield* MeshSessions.MeshSessions;
    const request = yield* HttpServerRequest.HttpServerRequest;
    const peer = ingress.peerOf(request);
    if (Option.isNone(peer) || peer.value.forwarded === true) return notFound;
    const protocolVersions = meshServedProtocolVersions();
    const asked = yield* request.json.pipe(Effect.flatMap(decodeSessionRequest), Effect.option);
    if (Option.isSome(asked)) {
      // Presentation only: the kind never changes what the session may do.
      yield* (yield* MeshPresence.MeshPresence).observe(peer.value.controllerId, {
        kind: asked.value.clientKind,
        machine: asked.value.machine,
        app: `Noli ${asked.value.clientVersion}`,
      });
      const selected = selectMeshProtocolVersion(protocolVersions, asked.value.protocol);
      if (typeof selected === "string") {
        return HttpServerResponse.jsonUnsafe(
          {
            code: selected,
            protocolVersions,
            serverVersion: packageJson.version,
          } satisfies MeshSessionRefusal,
          { status: 409, headers: NO_STORE },
        );
      }
    }
    const kind = Option.isSome(asked) ? asked.value.clientKind : undefined;
    const helper = yield* MeshHelper.MeshHelper;
    return yield* Effect.zipWith(
      sessions.tokenFor(peer.value, kind),
      helper.honoursForwardedMark,
      (bearerToken, forwardedGuard) =>
        HttpServerResponse.jsonUnsafe(
          {
            bearerToken,
            protocolVersions,
            serverVersion: packageJson.version,
            ...(forwardedGuard ? { forwardedGuard: true } : {}),
          } satisfies MeshSessionGrant,
          { headers: NO_STORE },
        ),
    ).pipe(
      Effect.catch((error) =>
        Effect.logWarning("Refused a Mesh controller session", { reason: error.reason }).pipe(
          Effect.as(HttpServerResponse.empty({ status: 403 })),
        ),
      ),
    );
  }),
);

/**
 * `/api/mesh/update` answers only a controller through the ingress whose Mesh grant here carries
 * environment:maintain: full control does, chat only does not. Unversioned, so an older server
 * can still update.
 */
const updateRefusal = Effect.fnUntraced(function* () {
  const ingress = yield* MeshIngress.MeshIngress;
  const peer = ingress.peerOf(yield* HttpServerRequest.HttpServerRequest);
  if (Option.isNone(peer) || peer.value.forwarded === true) return Option.some(notFound);
  const status = yield* (yield* MeshControl.MeshControl).status.pipe(Effect.option);
  const granted = Option.exists(status, (helper) =>
    helper.controllers.some(
      (grant) =>
        grant.controller_id === peer.value.controllerId &&
        MeshSessions.meshControllerScopes(grant.role).includes(AuthEnvironmentMaintainScope),
    ),
  );
  return granted ? Option.none() : Option.some(HttpServerResponse.empty({ status: 403 }));
});

export const layerUpdateRoutes = Layer.mergeAll(
  HttpRouter.add(
    "GET",
    Mesh.MESH_UPDATE_PATH,
    Effect.gen(function* () {
      const refused = yield* updateRefusal();
      if (Option.isSome(refused)) return refused.value;
      const status = yield* (yield* HeadlessUpdate.HeadlessUpdate).meshStatus;
      return HttpServerResponse.jsonUnsafe(status, { headers: NO_STORE });
    }),
  ),
  HttpRouter.add(
    "POST",
    Mesh.MESH_UPDATE_PATH,
    Effect.gen(function* () {
      const refused = yield* updateRefusal();
      if (Option.isSome(refused)) return refused.value;
      const body = yield* (yield* HttpServerRequest.HttpServerRequest).text.pipe(Effect.option);
      // An older controller sends no body. One that cannot be read must not install anything.
      const asked = Option.contains(body, "")
        ? Option.some<MeshUpdateRequest>({})
        : Option.flatMap(body, decodeUpdateRequest);
      if (Option.isNone(asked)) return HttpServerResponse.empty({ status: 400 });
      const updates = yield* HeadlessUpdate.HeadlessUpdate;
      return yield* updates.startDetached(asked.value.release).pipe(
        Effect.map((status) =>
          HttpServerResponse.jsonUnsafe(status, {
            status: meshUpdateRunning(status) ? 202 : 409,
            headers: NO_STORE,
          }),
        ),
        Effect.catchTags({
          HeadlessUpdateDetachError: (error) =>
            Effect.logWarning("Could not start an update a Mesh controller asked for", {
              command: error.command,
              exitCode: error.exitCode,
            }).pipe(Effect.as(HttpServerResponse.empty({ status: 500 }))),
        }),
      );
    }),
  ),
);

/**
 * Mesh management belongs to a person at this machine. A controller reaching in over the Mesh
 * must never approve pairings, revoke others or open routes onward from here.
 */
const localSession = Effect.fnUntraced(function* (scope: AuthEnvironmentScope) {
  const request = yield* HttpServerRequest.HttpServerRequest;
  if (Option.isSome((yield* MeshIngress.MeshIngress).peerOf(request))) return false;
  const auth = yield* EnvironmentAuth.EnvironmentAuth;
  const session = yield* auth.authenticateHttpRequest(request).pipe(Effect.option);
  return Option.exists(session, (value) => value.scopes.includes(scope));
});

const unauthorized = HttpServerResponse.empty({ status: 401 });
const meshFailure = (error: { readonly reason: string; readonly detail: string }) =>
  HttpServerResponse.jsonUnsafe(
    { reason: error.reason, detail: error.detail },
    { status: 409, headers: NO_STORE },
  );

const decodeCommand = Schema.decodeUnknownEffect(MeshCommand);
const decodeOpenRoute = Schema.decodeUnknownEffect(MeshOpenRouteInput);
const badRequest = HttpServerResponse.empty({ status: 400 });

const layerStatusRoute = HttpRouter.add(
  "GET",
  "/api/mesh/status",
  Effect.gen(function* () {
    if (!(yield* localSession(AuthAccessReadScope))) return unauthorized;
    return HttpServerResponse.jsonUnsafe(yield* (yield* Mesh.Mesh).status, { headers: NO_STORE });
  }),
);

/**
 * A long poll for clients outside the WebSocket (this machine's connection list): answers once
 * the helper's status moved past `after`, or with the same status after 25 s.
 */
const layerStatusWaitRoute = HttpRouter.add(
  "GET",
  "/api/mesh/status/wait",
  Effect.gen(function* () {
    if (!(yield* localSession(AuthAccessReadScope))) return unauthorized;
    const request = yield* HttpServerRequest.HttpServerRequest;
    const after = Number(new URL(request.url, "http://mesh.invalid").searchParams.get("after"));
    return HttpServerResponse.jsonUnsafe(
      yield* (yield* Mesh.Mesh).waitStatus(Number.isSafeInteger(after) ? after : -1),
      { headers: NO_STORE },
    );
  }),
);

const layerCommandRoute = HttpRouter.add(
  "POST",
  "/api/mesh/command",
  Effect.gen(function* () {
    if (!(yield* localSession(AuthAccessWriteScope))) return unauthorized;
    const request = yield* HttpServerRequest.HttpServerRequest;
    const command = yield* request.json.pipe(Effect.flatMap(decodeCommand), Effect.option);
    if (Option.isNone(command)) return badRequest;
    return yield* (yield* Mesh.Mesh).run(command.value).pipe(
      Effect.map((status) => HttpServerResponse.jsonUnsafe(status, { headers: NO_STORE })),
      Effect.catch((error) => Effect.succeed(meshFailure(error))),
    );
  }),
);

const layerRouteRoute = HttpRouter.add(
  "POST",
  "/api/mesh/route",
  Effect.gen(function* () {
    if (!(yield* localSession(AuthAccessWriteScope))) return unauthorized;
    const request = yield* HttpServerRequest.HttpServerRequest;
    const input = yield* request.json.pipe(Effect.flatMap(decodeOpenRoute), Effect.option);
    if (Option.isNone(input)) return badRequest;
    return yield* (yield* Mesh.Mesh)
      .openRoute(
        input.value.instanceId,
        // The icon this machine shows for itself, so the server it uses shows the same.
        Option.getOrUndefined(yield* Effect.option((yield* ServerMachine.ServerMachine).icon)),
      )
      .pipe(
        Effect.map((route) => HttpServerResponse.jsonUnsafe(route, { headers: NO_STORE })),
        Effect.catch((error) => Effect.succeed(meshFailure(error))),
      );
  }),
);

const layerSshRoute = HttpRouter.add(
  "POST",
  "/api/mesh/ssh",
  Effect.gen(function* () {
    if (!(yield* localSession(AuthAccessWriteScope))) return unauthorized;
    return yield* (yield* MeshSsh.MeshSsh).refresh.pipe(
      Effect.map((status) => HttpServerResponse.jsonUnsafe(status, { headers: NO_STORE })),
      Effect.catch((error) => Effect.succeed(meshFailure(error))),
    );
  }),
);

const decodeOpenInEditor = Schema.decodeUnknownEffect(MeshOpenInEditorInput);
const decodeOpenTerminal = Schema.decodeUnknownEffect(MeshOpenTerminalInput);

// POSIX, or a Windows drive's path without the characters no Windows file name holds: a quote would
// end the argument early in the shell there.
const REMOTE_PATH = /^(?:\/[^\0-\x1f\x7f]*|[A-Za-z]:[\\/][^\0-\x1f\x7f"<>|?*]*)$/;

/**
 * Opens a folder on a paired server in an editor or terminal on this machine. It runs here,
 * never on that server: the program reaches the folder over the server's managed OpenSSH alias.
 */
const openOverSsh = Effect.fn("MeshHttp.openOverSsh")(function* <
  A extends { readonly instanceId: string; readonly path: string },
  R,
>(
  decode: (input: unknown) => Effect.Effect<A, unknown>,
  open: (host: string, input: A) => Effect.Effect<void, MeshError, R>,
) {
  if (!(yield* localSession(AuthAccessWriteScope))) return unauthorized;
  const request = yield* HttpServerRequest.HttpServerRequest;
  const input = yield* request.json.pipe(Effect.flatMap(decode), Effect.option);
  // An exact absolute path on the paired server, which reaches it as one argument.
  if (Option.isNone(input) || !REMOTE_PATH.test(input.value.path)) {
    return badRequest;
  }
  return yield* (yield* MeshSsh.MeshSsh).aliasFor(input.value.instanceId).pipe(
    Effect.flatMap((host) => open(host, input.value)),
    Effect.map(() => HttpServerResponse.jsonUnsafe({}, { headers: NO_STORE })),
    Effect.catch((error) => Effect.succeed(meshFailure(error))),
  );
});

export const layerOpenRoutes = Layer.mergeAll(
  HttpRouter.add(
    "POST",
    "/api/mesh/editor",
    openOverSsh(decodeOpenInEditor, (host, { path, editor, position }) =>
      MeshEditorLaunch.openRemoteEditor({
        editor,
        host,
        path,
        ...(position === undefined ? {} : { position }),
      }),
    ),
  ),
  HttpRouter.add(
    "POST",
    "/api/mesh/terminal",
    openOverSsh(decodeOpenTerminal, (host, { path }) =>
      MeshTerminalLaunch.openRemoteTerminal({ host, path }),
    ),
  ),
);

export const layerRoutes = Layer.mergeAll(
  layerSessionRoute,
  layerUpdateRoutes,
  layerStatusRoute,
  layerStatusWaitRoute,
  layerCommandRoute,
  layerRouteRoute,
  layerSshRoute,
  layerOpenRoutes,
);
