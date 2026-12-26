// oxlint-disable effecttsgo/node-builtin-import -- the loopback status request needs node:http with a Unix socket path.
import * as NodeHttp from "node:http";
import type * as NodeNet from "node:net";

import {
  type EnvironmentMachineKind,
  type MeshCommand,
  MeshError,
  MESH_PROTOCOL_RANGE,
  type MeshRoute,
  MeshSessionGrant,
  MeshSessionRefusal,
  MeshSessionRequest,
  type MeshStatus,
  type MeshStatusUpdate,
  MeshUpdateRequest,
  MeshUpdateStatus,
  selectMeshProtocolVersion,
} from "@noli/contracts";
import * as Context from "effect/Context";
import type * as Duration from "effect/Duration";
import * as Effect from "effect/Effect";
import * as Fiber from "effect/Fiber";
import * as Layer from "effect/Layer";
import * as Option from "effect/Option";
import * as Ref from "effect/Ref";
import * as Schema from "effect/Schema";
import * as Stream from "effect/Stream";
import * as SubscriptionRef from "effect/SubscriptionRef";

import packageJson from "../../package.json" with { type: "json" };
import * as MeshControl from "./MeshControl.ts";
import * as MeshForward from "./MeshForward.ts";
import { MeshHelperStopped } from "./MeshHelper.ts";
import * as MeshPresence from "./MeshPresence.ts";
import * as MeshSessions from "./MeshSessions.ts";
import * as MeshSsh from "./MeshSsh.ts";

export const MESH_SESSION_PATH = "/api/mesh/session";
export const MESH_UPDATE_PATH = "/api/mesh/update";
const MESH_RESPONSE_LIMIT_BYTES = 16 * 1024;
const MESH_REQUEST_TIMEOUT = "15 seconds";
const HELPER_RETRY_MIN_MS = 100;
const HELPER_RETRY_MAX_MS = 15_000;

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
    role: controller.role,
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

const decodeSessionGrant = Schema.decodeUnknownEffect(Schema.fromJsonString(MeshSessionGrant));
const decodeSessionRefusal = Schema.decodeUnknownEffect(Schema.fromJsonString(MeshSessionRefusal));
const encodeUpdateRequest = Schema.encodeSync(Schema.fromJsonString(MeshUpdateRequest));
const decodeUpdateStatus = Schema.decodeUnknownEffect(Schema.fromJsonString(MeshUpdateStatus));
const encodeSessionRequest = Schema.encodeSync(Schema.fromJsonString(MeshSessionRequest));
// What this build speaks, and the icon this machine shows, sent to every paired server it opens a session on.
const sessionRequestBody = (machine: EnvironmentMachineKind | undefined) =>
  encodeSessionRequest({
    protocol: MESH_PROTOCOL_RANGE,
    clientVersion: packageJson.version,
    clientKind: "desktop",
    ...(machine === undefined ? {} : { machine }),
  });

/**
 * One request to a paired server over a dialled stream. The stream itself is the credential:
 * the server's helper verified this device's pinned key before bridging it.
 */
const meshRequest = (
  socket: NodeNet.Socket,
  method: "GET" | "POST",
  path: string,
  body?: string,
  limitBytes = MESH_RESPONSE_LIMIT_BYTES,
) =>
  Effect.callback<{ readonly status: number; readonly body: string }, MeshError>((resume) => {
    const request = NodeHttp.request(
      {
        createConnection: () => socket,
        method,
        path,
        headers: {
          host: "mesh.invalid",
          "content-length": String(Buffer.byteLength(body ?? "")),
          ...(body === undefined ? {} : { "content-type": "application/json" }),
          connection: "close",
        },
      },
      (response) => {
        let body = "";
        let bytes = 0;
        response.setEncoding("utf8");
        response.on("data", (chunk: string) => {
          body += chunk;
          bytes += Buffer.byteLength(chunk);
          if (bytes > limitBytes) request.destroy();
        });
        response.once("end", () =>
          resume(Effect.succeed({ status: response.statusCode ?? 0, body })),
        );
      },
    );
    request.once("error", () =>
      resume(
        Effect.fail(
          new MeshError({
            reason: "protocol",
            detail: "The paired server closed the Mesh stream.",
          }),
        ),
      ),
    );
    request.end(body);
    // The dial hands the socket over paused.
    socket.resume();
    return Effect.sync(() => {
      request.destroy();
      socket.destroy();
    });
  });

export interface MeshRequestLimits {
  readonly responseBytes: number;
  readonly timeout: Duration.Input;
}

export class Mesh extends Context.Service<
  Mesh,
  {
    /** Never fails: a missing helper is a status, because local work does not depend on it. */
    readonly status: Effect.Effect<MeshStatus>;
    readonly run: (command: MeshCommand) => Effect.Effect<MeshStatus, MeshError>;
    /**
     * A loopback route to a paired server and the session that server keeps for this device, or
     * which side must update when the two share no protocol version. `machine` is the icon this
     * machine shows for itself, so the server shows the same.
     */
    readonly openRoute: (
      instanceId: string,
      machine?: EnvironmentMachineKind,
    ) => Effect.Effect<MeshRoute, MeshError>;
    /** Whether a paired server can update itself, and how its update is going. */
    readonly updateStatus: (instanceId: string) => Effect.Effect<MeshUpdateStatus, MeshError>;
    /** Tells a paired server to update itself; answers once its update has started. */
    readonly requestUpdate: (
      instanceId: string,
      release?: string,
    ) => Effect.Effect<MeshUpdateStatus, MeshError>;
    /**
     * The status now, then each change the helper reports. The helper is followed by one
     * long poll, and only while something consumes this or `waitStatus`.
     */
    readonly statusChanges: Stream.Stream<MeshStatus>;
    /** The status once its sequence differs from `afterSeq`, or the same one after 25 s. */
    readonly waitStatus: (afterSeq: number) => Effect.Effect<MeshStatusUpdate>;
    /** One POST to a paired server's ingress API, with its own response and time bounds. */
    readonly post: (
      instanceId: string,
      path: string,
      body: string,
      limits: MeshRequestLimits,
    ) => Effect.Effect<{ readonly status: number; readonly body: string }, MeshError>;
  }
>()("noli/mesh/Mesh") {}

const make = Effect.gen(function* () {
  const control = yield* MeshControl.MeshControl;
  const forward = yield* MeshForward.MeshForward;
  const sessions = yield* MeshSessions.MeshSessions;
  const ssh = yield* MeshSsh.MeshSsh;
  const presence = yield* MeshPresence.MeshPresence;
  const unavailable = Effect.map(Ref.get(yield* MeshHelperStopped), (error): MeshStatus =>
    error === null ? UNAVAILABLE : { ...UNAVAILABLE, error },
  );

  const status = control.status.pipe(
    Effect.map(toStatus),
    Effect.catch(() => unavailable),
  );

  // Unavailable is published as sequence 0: the helper's own sequences start above it, and
  // asking it for sequence 0 answers at once once it is back.
  const latest = yield* SubscriptionRef.make<MeshStatusUpdate | null>(null);
  const runFork = Effect.runForkWith(yield* Effect.context<never>());
  // A pairing the host revoked or this device forgot elsewhere leaves with its SSH alias.
  let pairedServers: string | undefined;
  // Approving offers sharing only to a requester this machine found on the tailnet. A request
  // from one it has not looked for is published after looking, so the offer never changes on
  // screen and nobody has to run discovery before a machine asks.
  let lookedFor: ReadonlySet<string> = new Set();
  const withRequestersFound = (helper: MeshControl.HelperStatus) =>
    Effect.suspend(() => {
      const unfound = helper.pairings
        .filter(
          (pairing) =>
            pairing.direction === "incoming" &&
            pairing.state === "pending" &&
            !helper.peers.some((peer) => peer.instance_id === pairing.instance_id),
        )
        .map((pairing) => pairing.request_id);
      const fresh = unfound.some((requestId) => !lookedFor.has(requestId));
      lookedFor = new Set(unfound);
      return fresh
        ? control.statusAfter({ op: "discover" }).pipe(Effect.orElseSucceed(() => helper))
        : Effect.succeed(helper);
    });
  const publish = (seq: number, reported: MeshControl.HelperStatus) =>
    withRequestersFound(reported).pipe(
      Effect.flatMap((helper) => {
        const servers = helper.servers
          .map((server) => server.instance_id)
          .toSorted()
          .join(",");
        if (servers !== pairedServers) {
          pairedServers = servers;
          runFork(ssh.prune);
        }
        const next = toStatus(helper);
        return presence
          .discovered(next, false)
          .pipe(Effect.andThen(SubscriptionRef.set(latest, { seq, status: next })));
      }),
    );
  // The helper is usually still starting when the first follower asks, so the first retry is
  // soon. Kept outside `follow` so a follower that stops and starts again keeps the backoff.
  let helperRetryMs = HELPER_RETRY_MIN_MS;
  const follow = Effect.gen(function* () {
    while (true) {
      const current = yield* SubscriptionRef.get(latest);
      yield* control.statusWait(current?.seq ?? 0, MeshControl.MAX_STATUS_WAIT_MS).pipe(
        Effect.matchEffect({
          onSuccess: (answer) =>
            (answer.status === null ? Effect.void : publish(answer.seq, answer.status)).pipe(
              Effect.andThen(Effect.sync(() => (helperRetryMs = HELPER_RETRY_MIN_MS))),
            ),
          onFailure: () =>
            unavailable.pipe(
              Effect.flatMap((next) =>
                current?.status.available === false && current.status.error === next.error
                  ? Effect.void
                  : SubscriptionRef.set(latest, { seq: 0, status: next }),
              ),
              // The only timer: a helper that is down is asked again, less often each time.
              Effect.andThen(
                Effect.suspend(() => {
                  const delayMs = helperRetryMs;
                  helperRetryMs = Math.min(helperRetryMs * 2, HELPER_RETRY_MAX_MS);
                  return Effect.sleep(delayMs);
                }),
              ),
            ),
        }),
      );
    }
  });
  // The launcher in each alias's ProxyCommand may have moved since the last run.
  yield* Effect.forkScoped(ssh.rewrite);
  let followers = 0;
  let following: Fiber.Fiber<never> | undefined;
  const startFollowing = Effect.sync(() => {
    followers += 1;
    following ??= runFork(follow);
  });
  const stopFollowing = Effect.suspend(() => {
    followers -= 1;
    if (followers > 0 || following === undefined) return Effect.void;
    const fiber = following;
    following = undefined;
    return Fiber.interrupt(fiber);
  });
  yield* Effect.addFinalizer(() =>
    following === undefined ? Effect.void : Fiber.interrupt(following),
  );
  const known = SubscriptionRef.changes(latest).pipe(
    Stream.filter((entry): entry is MeshStatusUpdate => entry !== null),
  );

  const statusChanges: Mesh["Service"]["statusChanges"] = Stream.unwrap(
    Effect.acquireRelease(startFollowing, () => stopFollowing).pipe(
      Effect.as(known.pipe(Stream.map((entry) => entry.status))),
    ),
  );

  const waitStatus: Mesh["Service"]["waitStatus"] = Effect.fn("Mesh.waitStatus")(function* (
    afterSeq,
  ) {
    yield* Effect.acquireRelease(startFollowing, () => stopFollowing);
    const next = yield* known.pipe(
      Stream.filter((entry) => entry.seq !== afterSeq),
      Stream.runHead,
      Effect.timeoutOption(MeshControl.MAX_STATUS_WAIT_MS),
    );
    if (Option.isSome(next) && Option.isSome(next.value)) return next.value.value;
    // Unchanged for the whole wait.
    return (yield* SubscriptionRef.get(latest)) ?? { seq: afterSeq, status: UNAVAILABLE };
  }, Effect.scoped);

  const apply = (command: MeshCommand) => {
    switch (command._tag) {
      case "connect":
        return control.request({ op: "login" });
      case "disconnect":
        return control.request({ op: "disconnect" });
      case "discover":
        return control
          .statusAfter({ op: "discover" })
          .pipe(Effect.tap((helper) => presence.discovered(toStatus(helper), true)));
      case "startPairing":
        return control.startPairing(command.peerId);
      case "confirmPairing":
        return control.request({ op: "pair_confirm", request_id: command.requestId });
      case "approvePairing":
        return MeshControl.approvePairing(control, command.requestId, command.role);
      case "rejectPairing":
        return control.request({ op: "pair_reject", request_id: command.requestId });
      case "setControllerRole":
        // The helper closes the device's connections. Its session is not revoked, which it would
        // report as "pair again": each new connection names the new role, and admission bounds
        // the session by it.
        return MeshControl.setControllerRole(control, command.controllerId, command.role);
      case "revokeController":
        return control
          .request({ op: "revoke", controller_id: command.controllerId })
          .pipe(Effect.tap(() => sessions.end(command.controllerId)));
      case "forgetServer":
        return control.request({ op: "forget", instance_id: command.instanceId }).pipe(
          Effect.tap(() => forward.close(command.instanceId)),
          Effect.tap(() => ssh.prune),
        );
    }
  };

  const exchange = (
    instanceId: string,
    method: "GET" | "POST",
    path: string,
    body?: string,
    limits: MeshRequestLimits = {
      responseBytes: MESH_RESPONSE_LIMIT_BYTES,
      timeout: MESH_REQUEST_TIMEOUT,
    },
    announce = true,
  ) =>
    control.dial(instanceId, { forwarded: false }).pipe(
      Effect.mapError(MeshControl.toMeshError),
      Effect.flatMap((socket) =>
        meshRequest(socket, method, path, body, limits.responseBytes).pipe(
          Effect.timeoutOrElse({
            duration: limits.timeout,
            orElse: () =>
              Effect.fail(
                new MeshError({
                  reason: "unavailable",
                  detail: "The paired server did not answer in time.",
                }),
              ),
          }),
          Effect.tap(() => presence.serverReached(instanceId, announce)),
          Effect.ensuring(Effect.sync(() => socket.destroy())),
        ),
      ),
    );

  const openRoute: Mesh["Service"]["openRoute"] = Effect.fn("Mesh.openRoute")(
    function* (instanceId, machine) {
      const port = yield* forward
        .portFor(instanceId)
        .pipe(
          Effect.mapError(
            (error) => new MeshError({ reason: "unavailable", detail: error.message }),
          ),
        );
      const response = yield* exchange(
        instanceId,
        "POST",
        MESH_SESSION_PATH,
        sessionRequestBody(machine),
      );
      const route = {
        instanceId,
        httpBaseUrl: `http://127.0.0.1:${port}`,
        wsBaseUrl: `ws://127.0.0.1:${port}`,
      };
      const invalid = Effect.fail(
        new MeshError({
          reason: "protocol",
          detail: "The paired server answered with an invalid session.",
        }),
      );
      // The server shares no protocol version with this build. No session, but a route: its
      // unversioned update route still answers, so it can be told to update.
      if (response.status === 409) {
        const refusal = yield* decodeSessionRefusal(response.body).pipe(
          Effect.catchTags({ SchemaError: () => invalid }),
        );
        return {
          ...route,
          session: {
            _tag: "updateRequired",
            code: refusal.code,
            serverVersion: refusal.serverVersion,
          },
        } satisfies MeshRoute;
      }
      if (response.status !== 200) {
        return yield* new MeshError({
          reason: "protocol",
          detail: "The paired server did not open a session for this device.",
        });
      }
      const grant = yield* decodeSessionGrant(response.body).pipe(
        Effect.catchTags({ SchemaError: () => invalid }),
      );
      // An older server lists no versions and checked nothing; the descriptor's protocol version
      // still decides when the client connects.
      const selected =
        grant.protocolVersions === undefined
          ? undefined
          : selectMeshProtocolVersion(grant.protocolVersions, MESH_PROTOCOL_RANGE);
      if (typeof selected === "string") {
        return {
          ...route,
          session: {
            _tag: "updateRequired",
            code: selected,
            serverVersion: grant.serverVersion ?? "",
          },
        } satisfies MeshRoute;
      }
      return {
        ...route,
        session: { _tag: "granted", bearerToken: grant.bearerToken },
      } satisfies MeshRoute;
    },
  );

  // Untraced: `updateStatus` and `requestUpdate` name the span.
  const update = Effect.fnUntraced(function* (
    instanceId: string,
    method: "GET" | "POST",
    body?: string,
  ) {
    const response = yield* exchange(instanceId, method, MESH_UPDATE_PATH, body);
    // A 409 carries the status too: the server did not start an update, and the status says why.
    if (response.status === 200 || response.status === 202 || response.status === 409) {
      return yield* decodeUpdateStatus(response.body).pipe(
        Effect.catchTags({
          SchemaError: () =>
            Effect.fail(
              new MeshError({
                reason: "protocol",
                detail: "The paired server answered with an invalid update status.",
              }),
            ),
        }),
      );
    }
    return yield* response.status === 403
      ? new MeshError({
          reason: "chat_only",
          detail: "The paired server does not let this device update it.",
        })
      : response.status === 404
        ? new MeshError({
            reason: "protocol",
            detail: "The paired server cannot be updated from another machine.",
          })
        : new MeshError({
            reason: "protocol",
            detail: "The paired server could not start its update.",
          });
  });

  return Mesh.of({
    status,
    statusChanges,
    waitStatus,
    run: Effect.fn("Mesh.run")(function* (command) {
      yield* apply(command).pipe(Effect.mapError(MeshControl.toMeshError));
      return yield* status;
    }),
    openRoute,
    post: Effect.fn("Mesh.post")(function* (instanceId, path, body, limits) {
      // Fleet sync is the only caller: its own requests must not wake it again.
      return yield* exchange(instanceId, "POST", path, body, limits, false);
    }),
    updateStatus: Effect.fn("Mesh.updateStatus")(function* (instanceId) {
      return yield* update(instanceId, "GET");
    }),
    requestUpdate: Effect.fn("Mesh.requestUpdate")(function* (instanceId, release) {
      return yield* update(
        instanceId,
        "POST",
        release === undefined ? undefined : encodeUpdateRequest({ release }),
      );
    }),
  });
});

export const layer = Layer.effect(Mesh, make);
