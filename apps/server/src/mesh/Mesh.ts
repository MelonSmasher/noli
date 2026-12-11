// @effect-diagnostics nodeBuiltinImport:off
import * as NodeHttp from "node:http";
import type * as NodeNet from "node:net";

import {
  type MeshCommand,
  MeshError,
  type MeshRoute,
  MeshSessionGrant,
  type MeshStatus,
} from "@t3tools/contracts";
import * as Context from "effect/Context";
import * as Effect from "effect/Effect";
import * as Layer from "effect/Layer";
import * as Schema from "effect/Schema";

import * as MeshControl from "./MeshControl.ts";
import * as MeshForward from "./MeshForward.ts";
import * as MeshSessions from "./MeshSessions.ts";

export const MESH_SESSION_PATH = "/api/mesh/session";
const SESSION_GRANT_LIMIT_BYTES = 16 * 1024;
const SESSION_GRANT_TIMEOUT = "15 seconds";

const UNAVAILABLE: MeshStatus = {
  available: false,
  enabled: false,
  state: "unavailable",
  authUrl: null,
  error: null,
  instanceId: "",
  name: "",
  peers: [],
  servers: [],
  controllers: [],
  pairings: [],
};

const toStatus = (status: MeshControl.HelperStatus): MeshStatus => ({
  available: true,
  enabled: status.enabled,
  state: status.state,
  authUrl: status.auth_url,
  error: status.error,
  instanceId: status.instance_id,
  name: status.name,
  peers: status.peers.map((peer) => ({
    peerId: peer.peer_id,
    instanceId: peer.instance_id,
    name: peer.name,
    online: peer.online,
    paired: peer.paired,
  })),
  servers: status.servers.map((server) => ({
    instanceId: server.instance_id,
    peerId: server.peer_id,
    name: server.name,
  })),
  controllers: status.controllers.map((controller) => ({
    controllerId: controller.controller_id,
    name: controller.name,
    createdMs: controller.created_ms,
  })),
  pairings: status.pairings.map((pairing) => ({
    requestId: pairing.request_id,
    peerId: pairing.peer_id,
    instanceId: pairing.instance_id,
    name: pairing.name,
    direction: pairing.direction,
    code: pairing.code,
    state: pairing.state,
    expiresMs: pairing.expires_ms,
    error: pairing.error,
  })),
});

const toMeshError = (error: MeshControl.MeshControlError) =>
  new MeshError({
    reason:
      error._tag === "MeshHelperRejectedError"
        ? "rejected"
        : error._tag === "MeshHelperUnavailableError"
          ? "unavailable"
          : "protocol",
    detail: error.message,
  });

const decodeSessionGrant = Schema.decodeUnknownEffect(Schema.fromJsonString(MeshSessionGrant));

/**
 * Asks the paired server for the session it keeps for this device. The stream itself is the
 * credential: the server's helper verified this device's pinned key before bridging it.
 */
const requestSessionGrant = (socket: NodeNet.Socket) =>
  Effect.callback<string, MeshError>((resume) => {
    const refused = (detail: string) =>
      resume(Effect.fail(new MeshError({ reason: "protocol", detail })));
    const request = NodeHttp.request(
      {
        createConnection: () => socket,
        method: "POST",
        path: MESH_SESSION_PATH,
        headers: { host: "mesh.invalid", "content-length": "0", connection: "close" },
      },
      (response) => {
        let body = "";
        response.setEncoding("utf8");
        response.on("data", (chunk: string) => {
          body += chunk;
          if (body.length > SESSION_GRANT_LIMIT_BYTES) request.destroy();
        });
        response.once("end", () =>
          response.statusCode === 200
            ? resume(Effect.succeed(body))
            : refused("The paired server did not open a session for this device."),
        );
      },
    );
    request.once("error", () => refused("The paired server closed the Mesh stream."));
    request.end();
    // The dial hands the socket over paused.
    socket.resume();
    return Effect.sync(() => {
      request.destroy();
      socket.destroy();
    });
  });

export class Mesh extends Context.Service<
  Mesh,
  {
    /** Never fails: a missing helper is a status, because local work does not depend on it. */
    readonly status: Effect.Effect<MeshStatus>;
    readonly run: (command: MeshCommand) => Effect.Effect<MeshStatus, MeshError>;
    /** A loopback route to a paired server and the session that server keeps for this device. */
    readonly openRoute: (instanceId: string) => Effect.Effect<MeshRoute, MeshError>;
  }
>()("t3/mesh/Mesh") {}

const make = Effect.gen(function* () {
  const control = yield* MeshControl.MeshControl;
  const forward = yield* MeshForward.MeshForward;
  const sessions = yield* MeshSessions.MeshSessions;

  const status = control.status.pipe(
    Effect.map(toStatus),
    Effect.orElseSucceed(() => UNAVAILABLE),
  );

  const apply = (command: MeshCommand) => {
    switch (command._tag) {
      case "connect":
        return control.request({ op: "login" });
      case "disconnect":
        return control.request({ op: "disconnect" });
      case "discover":
        return control.request({ op: "discover" });
      case "startPairing":
        return control.startPairing(command.peerId);
      case "confirmPairing":
        return control.request({ op: "pair_confirm", request_id: command.requestId });
      case "approvePairing":
        return control.request({ op: "pair_approve", request_id: command.requestId });
      case "rejectPairing":
        return control.request({ op: "pair_reject", request_id: command.requestId });
      case "revokeController":
        return control
          .request({ op: "revoke", controller_id: command.controllerId })
          .pipe(Effect.tap(() => sessions.end(command.controllerId)));
      case "forgetServer":
        return control
          .request({ op: "forget", instance_id: command.instanceId })
          .pipe(Effect.tap(() => forward.close(command.instanceId)));
    }
  };

  const openRoute: Mesh["Service"]["openRoute"] = Effect.fn("Mesh.openRoute")(
    function* (instanceId) {
      const port = yield* forward
        .portFor(instanceId)
        .pipe(
          Effect.mapError(
            (error) => new MeshError({ reason: "unavailable", detail: error.message }),
          ),
        );
      const socket = yield* control.dial(instanceId).pipe(Effect.mapError(toMeshError));
      const grant = yield* requestSessionGrant(socket).pipe(
        Effect.flatMap(decodeSessionGrant),
        Effect.catchTags({
          SchemaError: () =>
            Effect.fail(
              new MeshError({
                reason: "protocol",
                detail: "The paired server answered with an invalid session.",
              }),
            ),
        }),
        Effect.timeoutOrElse({
          duration: SESSION_GRANT_TIMEOUT,
          orElse: () =>
            Effect.fail(
              new MeshError({
                reason: "unavailable",
                detail: "The paired server did not answer in time.",
              }),
            ),
        }),
        Effect.ensuring(Effect.sync(() => socket.destroy())),
      );
      return {
        instanceId,
        httpBaseUrl: `http://127.0.0.1:${port}`,
        wsBaseUrl: `ws://127.0.0.1:${port}`,
        bearerToken: grant.bearerToken,
      };
    },
  );

  return Mesh.of({
    status,
    run: Effect.fn("Mesh.run")(function* (command) {
      yield* apply(command).pipe(Effect.mapError(toMeshError));
      return yield* status;
    }),
    openRoute,
  });
});

export const layer = Layer.effect(Mesh, make);
