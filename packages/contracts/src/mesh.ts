import * as Schema from "effect/Schema";

import { EditorId, LaunchEditorInput } from "./editor.ts";
import { ForwardCompatibleOptional } from "./baseSchemas.ts";
import { EnvironmentMachineKind, ORCHESTRATION_PROTOCOL_VERSION } from "./environment.ts";
import { MeshClientKind } from "./meshPresence.ts";

/** A Noli application the Mesh helper found on the tailnet. */
export const MeshPeer = Schema.Struct({
  peerId: Schema.String,
  instanceId: Schema.String,
  name: Schema.String,
  online: Schema.Boolean,
  paired: Schema.Boolean,
});
export type MeshPeer = typeof MeshPeer.Type;

/** A server this device may control: an outgoing grant pinned to the server's key. */
export const MeshPairedServer = Schema.Struct({
  instanceId: Schema.String,
  peerId: Schema.String,
  name: Schema.String,
});
export type MeshPairedServer = typeof MeshPairedServer.Type;

/**
 * What a host lets a controller do, chosen when it approves the pairing and changeable later
 * (`setControllerRole`). Fleet sync is offered only for a machine this one discovered as a server
 * (`meshOffersFleetSync`). Chat only (`control_no_ssh`) keeps the controller off SSH, terminals,
 * files and loopback previews.
 */
export const MeshControllerRole = Schema.Literals([
  "control",
  "control_fleet_sync",
  "control_no_ssh",
]);
export type MeshControllerRole = typeof MeshControllerRole.Type;

/** A device that may control this server: an incoming grant. */
export const MeshController = Schema.Struct({
  controllerId: Schema.String,
  name: Schema.String,
  createdMs: Schema.Number,
  /** The helper's own role text: a newer helper may report a role this build does not know. */
  role: Schema.String,
});
export type MeshController = typeof MeshController.Type;

export const MeshPairing = Schema.Struct({
  requestId: Schema.String,
  peerId: Schema.String,
  instanceId: Schema.String,
  name: Schema.String,
  direction: Schema.Literals(["incoming", "outgoing"]),
  /** `xxxx-xxxx-xxxx-xxxx`, computed on each device and never sent. Empty once decided. */
  code: Schema.String,
  state: Schema.String,
  expiresMs: Schema.Number,
  error: Schema.NullOr(Schema.String),
});
export type MeshPairing = typeof MeshPairing.Type;

export const MeshStatus = Schema.Struct({
  /** False while the helper process is missing or not answering; every list is then empty. */
  available: Schema.Boolean,
  enabled: Schema.Boolean,
  /** The helper's own state: disabled, starting, needs_login, online, error, policy_requires_logs. */
  state: Schema.String,
  authUrl: Schema.NullOr(Schema.String),
  error: Schema.NullOr(Schema.String),
  instanceId: Schema.String,
  name: Schema.String,
  peers: Schema.Array(MeshPeer),
  servers: Schema.Array(MeshPairedServer),
  controllers: Schema.Array(MeshController),
  pairings: Schema.Array(MeshPairing),
});
export type MeshStatus = typeof MeshStatus.Type;

/** `GET /api/mesh/status/wait`: the status once its sequence moved past the one the caller had. */
export const MeshStatusUpdate = Schema.Struct({ seq: Schema.Number, status: MeshStatus });
export type MeshStatusUpdate = typeof MeshStatusUpdate.Type;

/**
 * Whether approving `pairing` may grant fleet sync: only an incoming request from a machine this
 * one discovered, which makes it a server. A phone only dials out, so discovery never finds it.
 */
export const meshOffersFleetSync = (
  status: { readonly peers: ReadonlyArray<Pick<MeshPeer, "instanceId">> },
  pairing: Pick<MeshPairing, "direction" | "instanceId">,
) =>
  pairing.direction === "incoming" &&
  status.peers.some((peer) => peer.instanceId === pairing.instanceId);

/** Whether a paired controller's access may be raised to fleet sync. Its id is its instance id. */
export const meshControllerOffersFleetSync = (
  status: { readonly peers: ReadonlyArray<Pick<MeshPeer, "instanceId">> },
  controllerId: string,
) => meshOffersFleetSync(status, { direction: "incoming", instanceId: controllerId });

export const MeshCommand = Schema.Union([
  Schema.TaggedStruct("connect", {}),
  Schema.TaggedStruct("disconnect", {}),
  Schema.TaggedStruct("discover", {}),
  Schema.TaggedStruct("startPairing", { peerId: Schema.String }),
  Schema.TaggedStruct("confirmPairing", { requestId: Schema.String }),
  Schema.TaggedStruct("approvePairing", {
    requestId: Schema.String,
    /** Omitted means `control`. */
    role: Schema.optionalKey(MeshControllerRole),
  }),
  Schema.TaggedStruct("rejectPairing", { requestId: Schema.String }),
  Schema.TaggedStruct("setControllerRole", {
    controllerId: Schema.String,
    role: MeshControllerRole,
  }),
  Schema.TaggedStruct("revokeController", { controllerId: Schema.String }),
  Schema.TaggedStruct("forgetServer", { instanceId: Schema.String }),
]);
export type MeshCommand = typeof MeshCommand.Type;

export const MeshOpenRouteInput = Schema.Struct({ instanceId: Schema.String });
export type MeshOpenRouteInput = typeof MeshOpenRouteInput.Type;

/** Which side must update before two machines share a protocol version. */
export const MeshUpdateRequired = Schema.Literals([
  "client_update_required",
  "server_update_required",
]);
export type MeshUpdateRequired = typeof MeshUpdateRequired.Type;

/** The protocol versions a build speaks: the orchestration protocol its clients and server use. */
export const MeshProtocolRange = Schema.Struct({ min: Schema.Number, max: Schema.Number });
export type MeshProtocolRange = typeof MeshProtocolRange.Type;

export const MESH_PROTOCOL_RANGE: MeshProtocolRange = {
  min: ORCHESTRATION_PROTOCOL_VERSION,
  max: ORCHESTRATION_PROTOCOL_VERSION,
};

/** Every version this build serves, oldest first. */
export const meshServedProtocolVersions = (range: MeshProtocolRange = MESH_PROTOCOL_RANGE) =>
  Array.from({ length: range.max - range.min + 1 }, (_, index) => range.min + index);

/**
 * The newest version both sides speak, or which side must update. A server that lists versions
 * both older and newer than ours but none inside skipped versions every release keeps, so the
 * server updates; only a server whose every version is newer than ours makes this side update.
 */
export const selectMeshProtocolVersion = (
  server: ReadonlyArray<number>,
  ours: MeshProtocolRange,
): number | MeshUpdateRequired => {
  const shared = server.filter((version) => version >= ours.min && version <= ours.max);
  if (shared.length > 0) return Math.max(...shared);
  return server.length > 0 && server.every((version) => version > ours.max)
    ? "client_update_required"
    : "server_update_required";
};

/**
 * What a controller sends on `POST /api/mesh/session`. An older controller sends no body, or
 * one without `clientKind` or `machine`. `machine` is the icon the controller shows for itself,
 * so the server shows the same; a kind this build lacks reads as absent.
 */
export const MeshSessionRequest = Schema.Struct({
  protocol: MeshProtocolRange,
  clientVersion: Schema.String,
  clientKind: Schema.optionalKey(MeshClientKind),
  machine: ForwardCompatibleOptional(EnvironmentMachineKind),
});
export type MeshSessionRequest = typeof MeshSessionRequest.Type;

/**
 * What a server answers a paired controller on `POST /api/mesh/session`. The versions are
 * optional so a controller still reads an older server's grant.
 */
export const MeshSessionGrant = Schema.Struct({
  bearerToken: Schema.String,
  protocolVersions: Schema.optionalKey(Schema.Array(Schema.Number)),
  serverVersion: Schema.optionalKey(Schema.String),
  /**
   * Present while this server's Mesh helper passes the forwarded mark through and so refuses
   * identity-only paths to forwarded streams. A client that forwards a loopback port for any app
   * on its device (the phone) forwards only when it is present.
   */
  forwardedGuard: Schema.optionalKey(Schema.Literal(true)),
});
export type MeshSessionGrant = typeof MeshSessionGrant.Type;

/** A server's 409 on `POST /api/mesh/session`: the two builds share no protocol version. */
export const MeshSessionRefusal = Schema.Struct({
  code: MeshUpdateRequired,
  protocolVersions: Schema.Array(Schema.Number),
  serverVersion: Schema.String,
});
export type MeshSessionRefusal = typeof MeshSessionRefusal.Type;

/**
 * How a client on this machine reaches a paired server: a loopback listener bridged through the
 * helper, and the session the server keeps for this device's Mesh identity, or which side must
 * update first. Updating is still possible then: `/api/mesh/update` is unversioned.
 */
export const MeshRoute = Schema.Struct({
  instanceId: Schema.String,
  httpBaseUrl: Schema.String,
  wsBaseUrl: Schema.String,
  session: Schema.Union([
    Schema.TaggedStruct("granted", { bearerToken: Schema.String }),
    Schema.TaggedStruct("updateRequired", {
      code: MeshUpdateRequired,
      serverVersion: Schema.String,
    }),
  ]),
});
export type MeshRoute = typeof MeshRoute.Type;

/** Names one paired server, as this device knows it. */
export const MeshServerInput = Schema.Struct({ instanceId: Schema.String });
export type MeshServerInput = typeof MeshServerInput.Type;

/** The paired server to update, or without `instanceId` the server asked, which needs no Mesh. */
export const MeshUpdateInput = Schema.Struct({ instanceId: Schema.optionalKey(Schema.String) });
export type MeshUpdateInput = typeof MeshUpdateInput.Type;

/**
 * The version whose Update was clicked. A server that offers another one by then starts nothing
 * and answers with the new offer. Older controllers name none and get what is offered.
 */
export const MeshUpdateRequest = Schema.Struct({
  release: Schema.optionalKey(Schema.String.check(Schema.isMaxLength(64))),
});
export type MeshUpdateRequest = typeof MeshUpdateRequest.Type;

export const MeshRequestUpdateInput = Schema.Struct({
  ...MeshUpdateInput.fields,
  ...MeshUpdateRequest.fields,
});
export type MeshRequestUpdateInput = typeof MeshRequestUpdateInput.Type;

/** The OpenSSH alias this machine wrote for a paired server, e.g. `noli-build-box`. */
export const MeshSshAlias = Schema.Struct({ instanceId: Schema.String, host: Schema.String });
export type MeshSshAlias = typeof MeshSshAlias.Type;

/**
 * Whether `~/.ssh/config` reads the aliases. `absent` and `moved` (the block is not first, or was
 * changed): Noli puts its block at the top only after the user agrees. `linked` (the file is a
 * link): Noli leaves the file alone, and the user puts `includeLines` at its top.
 */
export const MeshSshConfigState = Schema.Literals(["included", "absent", "moved", "linked"]);
export type MeshSshConfigState = typeof MeshSshConfigState.Type;

/** This machine's managed OpenSSH aliases for its paired servers. */
export const MeshSshStatus = Schema.Struct({
  /** False only on Windows, from a Noli that could not write them there yet. */
  supported: Schema.Boolean,
  config: MeshSshConfigState,
  /** The block that goes first in `~/.ssh/config`. */
  includeLines: Schema.String,
  aliases: Schema.Array(MeshSshAlias),
});
export type MeshSshStatus = typeof MeshSshStatus.Type;

/** Opens a file or folder on a paired server in an editor on this machine, over the server's SSH alias. */
export const MeshOpenInEditorInput = Schema.Struct({
  instanceId: Schema.String,
  /** Absolute and exact, on the paired server. */
  path: Schema.String,
  editor: EditorId,
  position: LaunchEditorInput.fields.position,
});
export type MeshOpenInEditorInput = typeof MeshOpenInEditorInput.Type;

/** Opens a terminal on this machine with a shell in a folder on a paired server, over SSH. */
export const MeshOpenTerminalInput = Schema.Struct({
  instanceId: Schema.String,
  /** Absolute and exact, on the paired server. */
  path: Schema.String,
});
export type MeshOpenTerminalInput = typeof MeshOpenTerminalInput.Type;

/**
 * What a server answers a paired controller on `/api/mesh/update`. The route is unversioned so an
 * older server can still be told to update: keep this tiny, add only optional fields, and never
 * reference another contract from it.
 */
export const MeshUpdateStatus = Schema.Struct({
  v: Schema.Number,
  version: Schema.String,
  canUpdate: Schema.Boolean,
  /**
   * Why it cannot: `desktop`, `not_installed`, `package_manager` (the `.deb`; apt replaces it),
   * `no_service`, `unsupported_platform`, `unresolved`.
   */
  reason: Schema.optionalKey(Schema.String),
  /** A newer release: this server can install it, or with `reason`, it is what it is missing. */
  offer: Schema.optionalKey(Schema.Struct({ version: Schema.String })),
  /**
   * The update running or last left over: `starting`, `downloading`, `swapping`, `restarting`,
   * `health_check`; or the final `failed` (ended before switching, so updating again is fine),
   * `health_failed` and `interrupted` (both resolved on that machine).
   */
  attempt: Schema.optionalKey(Schema.Struct({ phase: Schema.String, to: Schema.String })),
  /** The desktop app runs this server and updates it, so `noli update` does not apply there. */
  desktop: Schema.optionalKey(Schema.Boolean),
});
export type MeshUpdateStatus = typeof MeshUpdateStatus.Type;

const FINAL_UPDATE_PHASES: Record<string, true> = {
  failed: true,
  health_failed: true,
  interrupted: true,
};

/** An update is running on that server: worth asking again until it ends. */
export const meshUpdateRunning = (status: MeshUpdateStatus) =>
  status.attempt !== undefined && !Object.hasOwn(FINAL_UPDATE_PHASES, status.attempt.phase);

/**
 * The QR pairing hint names this machine for a phone's discovery; it never pairs, and the emoji
 * comparison and approval still run. The instance id is the key's SHA-256, which Mesh Core checks
 * at pairing, so no fingerprint or name is carried. Version 1 was Noli 0.1's, with a name.
 */
export const MESH_PAIRING_HINT_VERSION = 2;
/** The longest payload a scanner reads, in characters. A valid hint is 131, all ASCII. */
export const MESH_PAIRING_HINT_MAX_LENGTH = 512;
export const MESH_PAIRING_HINT_LIFETIME_MS = 10 * 60 * 1000;
/** How far the scanning device's clock may run behind the machine's. */
export const MESH_PAIRING_HINT_CLOCK_SKEW_MS = 5 * 60 * 1000;

export interface MeshPairingHint {
  readonly instanceId: string;
  readonly expiresMs: number;
}

/**
 * Why a scanned code was refused: `oversized`; `not_noli` (another kind of code); `outdated` (Noli
 * 0.1's hint); `unknown_version` (a newer Noli's); `malformed`; `expired`; `future` (valid for
 * longer than any hint lives, so a clock is wrong or Noli did not make it).
 */
export type MeshPairingHintProblem =
  | "oversized"
  | "not_noli"
  | "outdated"
  | "unknown_version"
  | "malformed"
  | "expired"
  | "future";

export type DecodedMeshPairingHint =
  | { readonly ok: true; readonly hint: MeshPairingHint }
  | { readonly ok: false; readonly problem: MeshPairingHintProblem };

const PAIRING_HINT_INSTANCE_ID = /^[0-9a-f]{64}$/;
const PAIRING_HINT_FIELDS = "expires_ms,instance_id,noli_pairing_hint";

/** Whether `instanceId` is one a hint can name: 64 lowercase hex, as Mesh Core reports it. */
export const isMeshPairingHintInstanceId = (instanceId: string) =>
  PAIRING_HINT_INSTANCE_ID.test(instanceId);

/** The payload for this machine's instance id, valid from `nowMs`; null for an id Mesh Core never reports. */
export function encodeMeshPairingHint(
  instanceId: string,
  nowMs: number,
): { readonly text: string; readonly expiresMs: number } | null {
  if (!isMeshPairingHintInstanceId(instanceId) || !Number.isSafeInteger(nowMs)) return null;
  const expiresMs = nowMs + MESH_PAIRING_HINT_LIFETIME_MS;
  const text = JSON.stringify({
    noli_pairing_hint: MESH_PAIRING_HINT_VERSION,
    instance_id: instanceId,
    expires_ms: expiresMs,
  });
  return { text, expiresMs };
}

/**
 * Reads a scanned code at `nowMs`, strictly: only the encoder's exact text, so a code carries
 * nothing beside its three fields, not even a repeated key. Matching it against discovery is the
 * scanner's job, by instance id and never by name.
 */
export function decodeMeshPairingHint(text: string, nowMs: number): DecodedMeshPairingHint {
  const refuse = (problem: MeshPairingHintProblem): DecodedMeshPairingHint => ({
    ok: false,
    problem,
  });
  // A hint is ASCII, so its length bounds the parse; anything else fails the exact-text check.
  if (text.length > MESH_PAIRING_HINT_MAX_LENGTH) return refuse("oversized");
  let value: unknown;
  try {
    value = JSON.parse(text);
  } catch {
    return refuse("not_noli");
  }
  if (
    value === null ||
    typeof value !== "object" ||
    Array.isArray(value) ||
    !Object.hasOwn(value, "noli_pairing_hint")
  ) {
    return refuse("not_noli");
  }
  const record = value as Record<string, unknown>;
  const version = record.noli_pairing_hint;
  if (typeof version !== "number" || !Number.isSafeInteger(version) || version < 1) {
    return refuse("malformed");
  }
  if (version < MESH_PAIRING_HINT_VERSION) return refuse("outdated");
  if (version > MESH_PAIRING_HINT_VERSION) return refuse("unknown_version");
  const { instance_id: instanceId, expires_ms: expiresMs } = record;
  if (
    Object.keys(record).sort().join() !== PAIRING_HINT_FIELDS ||
    typeof instanceId !== "string" ||
    !isMeshPairingHintInstanceId(instanceId) ||
    typeof expiresMs !== "number" ||
    !Number.isSafeInteger(expiresMs)
  ) {
    return refuse("malformed");
  }
  // JSON.parse keeps the last of a repeated key: only the canonical text is a hint.
  if (
    text !==
    JSON.stringify({ noli_pairing_hint: version, instance_id: instanceId, expires_ms: expiresMs })
  ) {
    return refuse("malformed");
  }
  // A clock that isn't a time fails closed rather than passing every comparison below.
  if (!Number.isSafeInteger(nowMs) || expiresMs <= nowMs) return refuse("expired");
  if (expiresMs > nowMs + MESH_PAIRING_HINT_LIFETIME_MS + MESH_PAIRING_HINT_CLOCK_SKEW_MS) {
    return refuse("future");
  }
  return { ok: true, hint: { instanceId, expiresMs } };
}

export class MeshError extends Schema.TaggedError<MeshError>()("MeshError", {
  /**
   * `denied`: that server dropped its grant for this device, so pair again. `chat_only`: the grant
   * allows no SSH or updates. `rejected`: any other helper refusal, even an unreachable server.
   * `ssh_config_consent`: the user has to agree to Noli's block at the top of `~/.ssh/config`,
   * for the first time or because something moved it.
   */
  reason: Schema.Literals([
    "unavailable",
    "rejected",
    "denied",
    "chat_only",
    // That server's helper has no SSH: a Windows one that needs an update.
    "ssh_unsupported",
    "ssh_config_consent",
    "protocol",
    "not_local",
  ]),
  /** For `rejected`, the helper's own static application text; safe to show. */
  detail: Schema.String,
}) {
  override get message(): string {
    return this.detail;
  }
}
