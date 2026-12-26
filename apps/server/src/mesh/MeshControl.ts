import * as NodeNet from "node:net";

import * as Context from "effect/Context";
import * as Effect from "effect/Effect";
import * as Option from "effect/Option";
import * as Layer from "effect/Layer";
import * as Schema from "effect/Schema";

import {
  type MeshControllerRole,
  MeshError,
  meshControllerOffersFleetSync,
  meshOffersFleetSync,
} from "@noli/contracts";

import type { MeshContextRequest } from "./MeshContextIngress.ts";
import { meshEndpointAddress } from "./meshEndpoint.ts";
import * as MeshPaths from "./MeshPaths.ts";

const MAX_MESSAGE_BYTES = 1 << 20;
const CONTROL_TIMEOUT = "30 seconds";
/** The helper's own cap on `status_wait`, kept under `CONTROL_TIMEOUT`. */
export const MAX_STATUS_WAIT_MS = 25_000;

/** The helper is not running, or its socket did not answer. Local work is unaffected. */
export class MeshHelperUnavailableError extends Schema.TaggedError<MeshHelperUnavailableError>()(
  "MeshHelperUnavailableError",
  { cause: Schema.optionalKey(Schema.Defect()) },
) {
  override get message(): string {
    return "The Noli Mesh helper is unavailable. Local projects are still available.";
  }
}

/** The helper refused the request. `detail` is its own static application text. */
export class MeshHelperRejectedError extends Schema.TaggedError<MeshHelperRejectedError>()(
  "MeshHelperRejectedError",
  { detail: Schema.String },
) {
  override get message(): string {
    return this.detail;
  }
}

export class MeshHelperProtocolError extends Schema.TaggedError<MeshHelperProtocolError>()(
  "MeshHelperProtocolError",
  { cause: Schema.optionalKey(Schema.Defect()) },
) {
  override get message(): string {
    return "The Noli Mesh helper returned an invalid control response.";
  }
}

/**
 * The paired server answered but holds no grant for this device: it revoked it or never approved
 * it. Retrying cannot help; only pairing again can.
 */
export class MeshHelperDeniedError extends Schema.TaggedError<MeshHelperDeniedError>()(
  "MeshHelperDeniedError",
  {},
) {
  override get message(): string {
    return "That server no longer lets this device in. Pair with it again.";
  }
}

/**
 * The paired server holds a grant for this device, but a chat-only one: it refuses SSH, so
 * terminals and editors cannot reach it. Pairing again would not change that.
 */
export class MeshHelperChatOnlyError extends Schema.TaggedError<MeshHelperChatOnlyError>()(
  "MeshHelperChatOnlyError",
  {},
) {
  override get message(): string {
    return "This machine allows chat only from this device.";
  }
}

/** The paired server's helper has no SSH: a Windows one from before Mesh Core 0.2.1. */
export class MeshHelperSshUnsupportedError extends Schema.TaggedError<MeshHelperSshUnsupportedError>()(
  "MeshHelperSshUnsupportedError",
  {},
) {
  override get message(): string {
    return "Noli on that machine does not serve SSH. Update it there, then try again.";
  }
}

// Mesh Core's `ErrDenied`, `ErrSSHNotGranted` and `ErrSSHUnsupported`; the control protocol has no
// error codes.
const HELPER_DENIED_TEXT = "the paired server refused this device; pair with it again";
const HELPER_SSH_NOT_GRANTED_TEXT = "the paired server does not allow SSH for this device";
const HELPER_SSH_UNSUPPORTED_TEXT = "the paired server's operating system does not support SSH";
// Mesh Core's `decodeContextResponse`: the referenced server refused this scoped request.
const HELPER_CONTEXT_DENIED_TEXT = "context request denied";

export type MeshControlError =
  | MeshHelperUnavailableError
  | MeshHelperRejectedError
  | MeshHelperDeniedError
  | MeshHelperChatOnlyError
  | MeshHelperSshUnsupportedError
  | MeshHelperProtocolError;

/** The error for a refusal the helper reported as `text`. */
export const helperRefusal = (text: string) =>
  text === HELPER_DENIED_TEXT
    ? new MeshHelperDeniedError({})
    : text === HELPER_SSH_NOT_GRANTED_TEXT
      ? new MeshHelperChatOnlyError({})
      : text === HELPER_SSH_UNSUPPORTED_TEXT
        ? new MeshHelperSshUnsupportedError({})
        : new MeshHelperRejectedError({ detail: text.slice(0, 1024) });

const MESH_ERROR_REASONS = {
  MeshHelperRejectedError: "rejected",
  MeshHelperDeniedError: "denied",
  MeshHelperChatOnlyError: "chat_only",
  MeshHelperSshUnsupportedError: "ssh_unsupported",
  MeshHelperUnavailableError: "unavailable",
  MeshHelperProtocolError: "protocol",
} as const satisfies Record<MeshControlError["_tag"], MeshError["reason"]>;

export const toMeshError = (error: MeshControlError) =>
  new MeshError({ reason: MESH_ERROR_REASONS[error._tag], detail: error.message });

const HelperPairing = Schema.Struct({
  request_id: Schema.String,
  peer_id: Schema.String,
  instance_id: Schema.String,
  name: Schema.String,
  direction: Schema.Literals(["incoming", "outgoing"]),
  code: Schema.String,
  state: Schema.String,
  expires_ms: Schema.Number,
  error: Schema.NullOr(Schema.String),
});

/** The helper's control JSON (desktop_ipc contract 4). Unknown fields are ignored. */
export const HelperStatus = Schema.Struct({
  enabled: Schema.Boolean,
  state: Schema.String,
  auth_url: Schema.NullOr(Schema.String),
  error: Schema.NullOr(Schema.String),
  instance_id: Schema.String,
  name: Schema.String,
  peers: Schema.Array(
    Schema.Struct({
      peer_id: Schema.String,
      instance_id: Schema.String,
      name: Schema.String,
      online: Schema.Boolean,
      paired: Schema.Boolean,
    }),
  ),
  servers: Schema.Array(
    Schema.Struct({ instance_id: Schema.String, peer_id: Schema.String, name: Schema.String }),
  ),
  controllers: Schema.Array(
    Schema.Struct({
      controller_id: Schema.String,
      name: Schema.String,
      created_ms: Schema.Number,
      /** Changes whenever the controller pairs again, even with the same key. */
      generation: Schema.String,
      request_id: Schema.String,
      role: Schema.String,
    }),
  ),
  pairings: Schema.Array(HelperPairing),
  /** 1 when the helper relays scoped context requests (`context_request`); absent before that. */
  context_api: Schema.optionalKey(Schema.Number),
});
export type HelperStatus = typeof HelperStatus.Type;

/** `status_wait`'s answer: `status` is null when the wait timed out unchanged. */
const HelperStatusWait = Schema.Struct({ seq: Schema.Number, status: Schema.NullOr(HelperStatus) });
export type HelperStatusWait = typeof HelperStatusWait.Type;

export type HelperRequest =
  | { readonly op: "status" | "login" | "disconnect" | "logout" | "discover" }
  | { readonly op: "pair_start"; readonly peer_id: string }
  | {
      readonly op: "pair_confirm" | "pair_reject";
      readonly request_id: string;
    }
  | { readonly op: "pair_approve"; readonly request_id: string; readonly role: MeshControllerRole }
  | {
      readonly op: "set_role";
      readonly controller_id: string;
      readonly role: MeshControllerRole;
    }
  | { readonly op: "revoke"; readonly controller_id: string }
  | { readonly op: "forget"; readonly instance_id: string };

const ControlResponse = Schema.fromJsonString(
  Schema.Union([
    Schema.Struct({ ok: Schema.Literal(true), value: Schema.Unknown }),
    Schema.Struct({ ok: Schema.Literal(false), error: Schema.String }),
  ]),
);
const decodeControlResponse = Schema.decodeUnknownEffect(ControlResponse);
const decodeStatus = Schema.decodeUnknownEffect(HelperStatus);
const decodePairing = Schema.decodeUnknownEffect(HelperPairing);
const decodeSshInfo = Schema.decodeUnknownEffect(Schema.Struct({ host_key: Schema.String }));
const decodeStatusWait = Schema.decodeUnknownEffect(HelperStatusWait);
const decodeDialReply = Schema.decodeUnknownEffect(Schema.Struct({ forwarded: Schema.Boolean }));

export interface DialOptions {
  /**
   * The stream is bridged to something other than this server, such as a loopback port any
   * local program can open. The paired server then grants nothing on this device's identity
   * alone over it. Required, so every caller decides.
   */
  readonly forwarded: boolean;
}

export class MeshControl extends Context.Service<
  MeshControl,
  {
    readonly request: (request: HelperRequest) => Effect.Effect<unknown, MeshControlError>;
    readonly status: Effect.Effect<HelperStatus, MeshControlError>;
    /** Like `status`, after the helper applied `request` (login, discover). */
    readonly statusAfter: (request: HelperRequest) => Effect.Effect<HelperStatus, MeshControlError>;
    readonly startPairing: (
      peerId: string,
    ) => Effect.Effect<typeof HelperPairing.Type, MeshControlError>;
    /**
     * One authenticated stream to a paired server. The helper pins the server's key and enforces
     * the grant; this never names a network address. The caller owns the paused socket. A helper
     * that does not echo `forwarded` as asked is refused, so a forwarded stream is never unmarked.
     */
    readonly dial: (
      instanceId: string,
      options: DialOptions,
    ) => Effect.Effect<NodeNet.Socket, MeshControlError>;
    /** The SSH host key a paired server's helper serves, checked by the helper against its pin. */
    readonly sshInfo: (instanceId: string) => Effect.Effect<string, MeshControlError>;
    /**
     * Like `dial`, to the paired server's SSH service. A chat-only grant refuses it, and so does a
     * Windows helper from before Mesh Core 0.2.1.
     */
    readonly sshDial: (instanceId: string) => Effect.Effect<NodeNet.Socket, MeshControlError>;
    /**
     * The status once its sequence number differs from `afterSeq` (0 answers at once), or
     * `status: null` with `seq: afterSeq` when `timeoutMs` (at most 25 s) passed unchanged.
     */
    readonly statusWait: (
      afterSeq: number,
      timeoutMs: number,
    ) => Effect.Effect<HelperStatusWait, MeshControlError>;
    /**
     * One scoped request to the server with this instance id, answered by its context endpoint.
     * Needs no pairing or tunnel; that server authorizes the request by the reference it names.
     * Interrupting it closes the socket, which cancels the request on both machines.
     */
    readonly contextRequest: (
      instanceId: string,
      payload: MeshContextRequest,
    ) => Effect.Effect<unknown, MeshControlError>;
  }
>()("noli/mesh/MeshControl") {}

/**
 * Sends one request line and reads the response line. Bytes after that line belong to the
 * tunnel a dial opened, so they are pushed back for whoever takes the socket.
 */
const exchange = (address: string, request: object, keepOpen: boolean) =>
  Effect.callback<{ readonly line: string; readonly socket: NodeNet.Socket }, MeshControlError>(
    (resume) => {
      const socket = NodeNet.createConnection(address);
      let received = Buffer.alloc(0);
      const fail = (cause: unknown) => {
        socket.destroy();
        resume(Effect.fail(new MeshHelperUnavailableError({ cause })));
      };
      const onData = (chunk: Buffer) => {
        received = Buffer.concat([received, chunk]);
        const newline = received.indexOf(0x0a);
        if (newline < 0) {
          if (received.length > MAX_MESSAGE_BYTES) {
            socket.destroy();
            resume(Effect.fail(new MeshHelperProtocolError({})));
          }
          return;
        }
        socket.off("data", onData);
        socket.off("error", fail);
        socket.off("close", fail);
        socket.pause();
        const rest = received.subarray(newline + 1);
        if (rest.length > 0) socket.unshift(rest);
        if (!keepOpen) socket.destroy();
        resume(Effect.succeed({ line: received.subarray(0, newline).toString("utf8"), socket }));
      };
      socket.once("connect", () => socket.write(`${JSON.stringify(request)}\n`));
      socket.on("data", onData);
      socket.once("error", fail);
      socket.once("close", fail);
      return Effect.sync(() => socket.destroy());
    },
  );

const make = Effect.gen(function* () {
  const paths = yield* MeshPaths.MeshPaths;

  const call = Effect.fn("MeshControl.call")(function* (request: object, keepOpen: boolean) {
    const { line, socket } = yield* meshEndpointAddress(paths.controlPath).pipe(
      Effect.mapError((cause) => new MeshHelperUnavailableError({ cause })),
      Effect.flatMap((address) => exchange(address, request, keepOpen)),
      Effect.timeoutOrElse({
        duration: CONTROL_TIMEOUT,
        orElse: () => Effect.fail(new MeshHelperUnavailableError({})),
      }),
    );
    const response = yield* decodeControlResponse(line).pipe(
      Effect.mapError((cause) => new MeshHelperProtocolError({ cause })),
      Effect.tapError(() => Effect.sync(() => socket.destroy())),
    );
    if (!response.ok) {
      socket.destroy();
      return yield* helperRefusal(response.error);
    }
    return { value: response.value, socket };
  });

  const request: MeshControl["Service"]["request"] = (input) =>
    call(input, false).pipe(Effect.map((response) => response.value));

  const statusAfter: MeshControl["Service"]["statusAfter"] = (input) =>
    request(input).pipe(
      Effect.flatMap(decodeStatus),
      Effect.catchTags({
        SchemaError: (cause) => Effect.fail(new MeshHelperProtocolError({ cause })),
      }),
    );

  return MeshControl.of({
    request,
    status: statusAfter({ op: "status" }),
    statusAfter,
    startPairing: Effect.fn("MeshControl.startPairing")(function* (peerId) {
      return yield* request({ op: "pair_start", peer_id: peerId }).pipe(
        Effect.flatMap(decodePairing),
        Effect.catchTags({
          SchemaError: (cause) => Effect.fail(new MeshHelperProtocolError({ cause })),
        }),
      );
    }),
    dial: Effect.fn("MeshControl.dial")(function* (instanceId, options) {
      const { value, socket } = yield* call(
        { op: "dial", instance_id: instanceId, forwarded: options.forwarded },
        true,
      );
      const echoed = yield* decodeDialReply(value).pipe(Effect.option);
      if (Option.isNone(echoed) || echoed.value.forwarded !== options.forwarded) {
        socket.destroy();
        return yield* new MeshHelperProtocolError({});
      }
      return socket;
    }),
    sshInfo: Effect.fn("MeshControl.sshInfo")(function* (instanceId) {
      const { value } = yield* call({ op: "ssh_info", instance_id: instanceId }, false);
      return (yield* decodeSshInfo(value).pipe(
        Effect.mapError((cause) => new MeshHelperProtocolError({ cause })),
      )).host_key;
    }),
    sshDial: Effect.fn("MeshControl.sshDial")(function* (instanceId) {
      return (yield* call({ op: "ssh_dial", instance_id: instanceId }, true)).socket;
    }),
    statusWait: Effect.fn("MeshControl.statusWait")(function* (afterSeq, timeoutMs) {
      const timeout = Math.min(Math.max(0, Math.floor(timeoutMs)), MAX_STATUS_WAIT_MS);
      const { value } = yield* call(
        { op: "status_wait", after_seq: afterSeq, timeout_ms: timeout },
        false,
      );
      return yield* decodeStatusWait(value).pipe(
        Effect.mapError((cause) => new MeshHelperProtocolError({ cause })),
      );
    }),
    contextRequest: Effect.fn("MeshControl.contextRequest")(function* (instanceId, payload) {
      const { value } = yield* call(
        { op: "context_request", instance_id: instanceId, payload },
        false,
      ).pipe(
        Effect.catchTags({
          MeshHelperRejectedError: (error) =>
            Effect.fail(
              error.detail === HELPER_CONTEXT_DENIED_TEXT ? new MeshHelperDeniedError({}) : error,
            ),
        }),
      );
      return value;
    }),
  });
});

export const layer = Layer.effect(MeshControl, make);

/**
 * Approves an incoming pairing. Fleet sync is granted only to a requester this machine finds on
 * the tailnet, which makes it a server: a phone never listens, so it is never found. One not
 * found yet is looked for first, so nobody has to run discovery before approving.
 */
export const approvePairing = Effect.fn("MeshControl.approvePairing")(function* (
  control: MeshControl["Service"],
  requestId: string,
  role: MeshControllerRole = "control",
) {
  if (role === "control_fleet_sync") {
    const offered = (status: HelperStatus) => {
      const pairing = status.pairings.find((entry) => entry.request_id === requestId);
      return (
        pairing !== undefined &&
        meshOffersFleetSync(
          { peers: status.peers.map((peer) => ({ instanceId: peer.instance_id })) },
          { direction: pairing.direction, instanceId: pairing.instance_id },
        )
      );
    };
    if (
      !offered(yield* control.status) &&
      !offered(yield* control.statusAfter({ op: "discover" }))
    ) {
      return yield* new MeshHelperRejectedError({
        detail:
          "Fleet sync is only for a server this machine found on the tailnet. Approve without fleet sync.",
      });
    }
  }
  return yield* control.request({ op: "pair_approve", request_id: requestId, role });
});

const helperPeers = (status: HelperStatus) => ({
  peers: status.peers.map((peer) => ({ instanceId: peer.instance_id })),
});

/**
 * Changes what a paired device may do here, without pairing again. Fleet sync follows the same
 * rule as approval. Answers whether the role changed; the helper then closed the device's
 * connections, and each new one names the new role.
 */
export const setControllerRole = Effect.fn("MeshControl.setControllerRole")(function* (
  control: MeshControl["Service"],
  controllerId: string,
  role: MeshControllerRole,
) {
  const status = yield* control.status;
  const grant = status.controllers.find((entry) => entry.controller_id === controllerId);
  if (grant === undefined) {
    return yield* new MeshHelperRejectedError({
      detail: "That device is no longer paired with this machine.",
    });
  }
  if (grant.role === role) return false;
  if (
    role === "control_fleet_sync" &&
    !meshControllerOffersFleetSync(helperPeers(status), controllerId) &&
    !meshControllerOffersFleetSync(
      helperPeers(yield* control.statusAfter({ op: "discover" })),
      controllerId,
    )
  ) {
    return yield* new MeshHelperRejectedError({
      detail: "Sharing is only for a server this machine found on the tailnet.",
    });
  }
  yield* control.request({ op: "set_role", controller_id: controllerId, role });
  return true;
});

/** Whether this server granted the controller `control_fleet_sync`; not while the helper is silent. */
export const fleetSyncGranted = (controllerId: string) =>
  Effect.flatMap(MeshControl, (control) => control.status).pipe(
    Effect.map((status) =>
      status.controllers.some(
        (grant) => grant.controller_id === controllerId && grant.role === "control_fleet_sync",
      ),
    ),
    Effect.orElseSucceed(() => false),
  );
